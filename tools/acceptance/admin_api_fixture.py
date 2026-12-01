"""Loopback-only mock of the 7Board native admin API (acceptance fixture).

Binds to 127.0.0.1 only, uses the Python standard library exclusively and never
contacts a live panel, a real database or the network. Payload shapes match
frontends/packages/admin-api/src/index.ts exactly (success responses are bare
JSON; errors are {"error":"stable_code"}):

  POST /api/v1/admin/login         -> {token, token_type, expires_in, admin_id}
  POST /api/v1/admin/logout        -> {revoked}
  GET  /api/v1/admin/me            -> {id, email, display_name, roles}
  GET  /api/v1/admin/summary       -> AdminSummary (generated_at, users, subscriptions,
                                      plans, orders, fabric, traffic, legacy_samples)
  GET  /api/v1/admin/capabilities  -> AdminCapabilities (runtime, database, api_namespace,
                                      legacy_xboard_compatibility, features,
                                      bounded_page_limit, node_report_key_required)
  GET  /api/v1/admin/schema        -> AdminSchemaSnapshot (schema, table_count,
                                      column_count, truncated, columns[table, column,
                                      data_type, udt, nullable, position])
  GET  /api/v1/admin/audit?limit&cursor -> AdminAuditPage (items[id, request_id,
                                      actor_admin_id, action, resource_type, resource_id,
                                      outcome, details, created_at], next_cursor, limit)

Authentication is `Authorization: Bearer <token>`. Three fixed fixture tokens
are defined below; they are obvious placeholders, never real credentials:

  owner      -> normal 200
  non-owner  -> 401 {"error": "unauthorized"} (native v1 owner-only boundary)
  expired    -> 401 {"error": "unauthorized"}
  missing / unknown -> 401 {"error": "unauthorized"}

The XBoard v2 admin user surface is mocked too, under any admin path
(`/api/v2/<admin_path>/...`) and using the passport envelope
({"status":"success","message":"操作成功","data":<data>,"error":null}):

  GET  /api/v2/<admin_path>/user/fetch?current&pageSize&search
                                            -> {data:[<user>], total, current, pageSize}
                                               over a fixed three-row sample; `search`
                                               is a case-insensitive email substring.
  GET  /api/v2/<admin_path>/plan/fetch    -> passport {data:[<plan>]} over two
                                               fixed plan samples. `transfer_enable`
                                               is GiB, `speed_limit` is Mbps and
                                               legacy price fields are integer minor
                                               units.
  POST /api/v2/<admin_path>/plan/save
  POST /api/v2/<admin_path>/plan/update   -> fixed passport {data:true}; bodies
                                               are drained and never persisted or
                                               echoed.
  POST /api/v2/<admin_path>/user/ban          -> {updated, scope}
  POST /api/v2/<admin_path>/user/resetTraffic -> {updated, scope}
  POST /api/v2/<admin_path>/user/batchUpdate  -> {updated, scope}  (scope is always
                                                 "selected"; a fixed count, so the
                                                 response is identical for every
                                                 body -- the request is not persisted)
  POST /api/v2/<admin_path>/user/batchDelete  -> {updated, scope}  (scope is always
                                                 "selected"; same fixed shape as
                                                 batchUpdate, body drained)
  POST /api/v2/<admin_path>/user/resetSecret  -> {id, uuid}  (uuid is a fixed
                                                 placeholder, never a real secret)
  POST /api/v2/<admin_path>/user/save         -> {id, native_id, updated}  (id is
                                                 a fixed compat_user_id placeholder,
                                                 native_id a fixed UUID placeholder)
  POST /api/v2/<admin_path>/user/setInviteUser -> true (fixed passport `data`)
  POST /api/v2/<admin_path>/user/update       -> true  (the v2 admin update handler
                                                 returns a bare boolean as `data`)
  GET  /api/v2/<admin_path>/server/manage/fetch
                                            -> bare {data:[<node>]} over two fixed
                                                 node samples (not a passport envelope).
  POST /api/v2/<admin_path>/server/manage/save
  POST /api/v2/<admin_path>/server/manage/update
  POST /api/v2/<admin_path>/server/manage/drop
                                            -> fixed passport {data:true}; the body
                                                 is drained and never stored or echoed.
  GET  /api/v2/<admin_path>/user/history?user_id|id&current&pageSize
                                            -> {data:[], total:0, current, pageSize}
                                                 inside the fixed passport envelope;
                                                 user_id/id are accepted but never echoed.
  POST /api/v2/<admin_path>/user/dumpCSV      -> raw selected-user CSV export over
                                                 the fixed sample: UTF-8 BOM + header
                                                 "email,balance_minor,
                                                 commission_balance_minor,
                                                 traffic_limit_bytes,
                                                 traffic_used_bytes,u,d,expired_at,
                                                 plan", CRLF rows, every cell quoted
                                                 and formula-prefixed. Content-Type
                                                 text/csv; charset=utf-8 and
                                                 Content-Disposition attachment;
                                                 filename=users.csv. The body is
                                                 drained and the response is fixed,
                                                 independent of it.

Query switches:

  ?degraded=1     (summary) -> stale/shadow snapshot inside the exact AdminSummary
                               shape: generated_at and traffic.last_batch_at are null
                               and the live counters (traffic.*, fabric.online_*) are 0.
  ?cursor=<id>    (audit)   -> next page; the first page's next_cursor is 42, so
                               cursor=42 returns page two.
  ?unavailable=1  (any)     -> 503 {"error": "database_unavailable"}

No SQL, host, token or secret value is ever echoed. Request bodies (including any
login password and any v2 action body such as user ids or scope) are drained and
discarded: never logged, stored or returned. The request log records method and
path only -- never the query string, Authorization header or body.
"""
import argparse
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

MAX_BODY_BYTES = 8192
SESSION_TTL_SECONDS = 8 * 3600
AUDIT_PAGE_SIZE = 2

# Fixed, non-secret fixture tokens (placeholders, not real credentials).
OWNER_TOKEN = 'fixture-admin-owner-token'
NON_OWNER_TOKEN = 'fixture-admin-nonowner-token'
EXPIRED_TOKEN = 'fixture-admin-expired-token'

FIXTURE_ADMIN_ID = 1  # AdminProfile.id / AdminSession.admin_id are numbers.
FIXTURE_ADMIN_EMAIL = 'admin@example.test'
FIXTURE_ADMIN_DISPLAY_NAME = 'Fixture Owner'
FIXTURE_ADMIN_ROLES = ['owner']
# PostgreSQL timestamptz text shape returned by the native handlers.
FIXTURE_GENERATED_AT = '2023-11-14 22:13:20+00'
FIXTURE_LAST_BATCH_AT = '2023-11-14 22:10:00+00'

ADMIN_GET_PATHS = (
    '/api/v1/admin/me',
    '/api/v1/admin/summary',
    '/api/v1/admin/capabilities',
    '/api/v1/admin/schema',
    '/api/v1/admin/audit',
)
ADMIN_POST_PATHS = (
    '/api/v1/admin/login',
    '/api/v1/admin/logout',
)

ERROR_STATUS = {
    'unauthorized': 401,
    'forbidden': 403,
    'not_found': 404,
    'method_not_allowed': 405,
    'database_unavailable': 503,
    'internal_error': 500,
}

# Fixed v2 admin user sample (shape of user_json in src/native/xboard_admin.rs).
# Emails are obvious placeholders; no real account data is present.
V2_USERS = [
    {
        'id': 1001,
        'native_id': '11111111-1111-4111-8111-111111111111',
        'email': 'alice@example.test',
        'status': 1,
        'banned': False,
        'is_admin': False,
        'is_staff': False,
        'balance': 1200,
        'commission_balance': 0,
        'transfer_enable': 107374182400,
        'total_used': 5368709120,
        'u': 1073741824,
        'd': 4294967296,
        'expired_at': 1893456000,
        'plan_id': 1,
        'plan': {'id': 1, 'name': 'Standard'},
        'invite_user': {'id': None, 'email': None},
        'discount': None,
        'commission_rate': None,
        'commission_type': 0,
        'device_limit': 3,
        'speed_limit': 100,
        'remarks': None,
        'created_at': 1699920000,
        'updated_at': 1699920000,
    },
    {
        'id': 1002,
        'native_id': '22222222-2222-4222-8222-222222222222',
        'email': 'bob@example.test',
        'status': 0,
        'banned': True,
        'is_admin': False,
        'is_staff': False,
        'balance': 0,
        'commission_balance': 250,
        'transfer_enable': 53687091200,
        'total_used': 53687091200,
        'u': 0,
        'd': 0,
        'expired_at': 1700000000,
        'plan_id': 2,
        'plan': {'id': 2, 'name': 'Lite'},
        'invite_user': {'id': 1001, 'email': 'alice@example.test'},
        'discount': 10,
        'commission_rate': 5,
        'commission_type': 1,
        'device_limit': None,
        'speed_limit': 0,
        'remarks': 'fixture',
        'created_at': 1699920100,
        'updated_at': 1699920200,
    },
    {
        'id': 1003,
        'native_id': '33333333-3333-4333-8333-333333333333',
        'email': 'carol@example.test',
        'status': 1,
        'banned': False,
        'is_admin': False,
        'is_staff': True,
        'balance': 500,
        'commission_balance': 0,
        'transfer_enable': 10737418240,
        'total_used': 1073741824,
        'u': 536870912,
        'd': 536870912,
        'expired_at': None,
        'plan_id': None,
        'plan': {'id': None, 'name': None},
        'invite_user': {'id': None, 'email': None},
        'discount': None,
        'commission_rate': None,
        'commission_type': 0,
        'device_limit': 5,
        'speed_limit': 200,
        'remarks': None,
        'created_at': 1699920300,
        'updated_at': 1699920400,
    },
]

# Fixed, non-secret placeholders used by the resetSecret and save responses.
FIXTURE_USER_NATIVE_ID = '1f0b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d'
FIXTURE_RESET_SECRET_UUID = '3f1c9d2a-7b64-4e51-9a0d-2c8e5f6b1a44'
# compat_user_id returned by user/save (users.compat_user_id is a bigint).
FIXTURE_USER_COMPAT_ID = 1004

# Fixed XBoard v2 admin plan samples. `transfer_enable` is GiB, `speed_limit`
# is Mbps, and all legacy price fields are integer minor units. The values are
# placeholders only; plan write bodies are drained and never used to mutate them.
V2_PLANS = [
    {
        'id': 1,
        'group_id': None,
        'name': 'Fixture Standard',
        'tags': ['fixture', 'standard'],
        'content': 'Stable fixture plan',
        'capacity_limit': 100,
        'transfer_enable': 100,
        'speed_limit': 100,
        'device_limit': 3,
        'show': True,
        'sell': True,
        'renew': True,
        'reset_traffic_method': 0,
        'sort': 10,
        'month_price': 1200,
        'quarter_price': 3300,
        'half_year_price': 6000,
        'year_price': 10800,
        'two_year_price': 19200,
        'three_year_price': 27000,
        'onetime_price': 50000,
        'reset_price': 300,
        'created_at': 1699920000,
        'updated_at': 1699920000,
    },
    {
        'id': 2,
        'group_id': None,
        'name': 'Fixture Lite',
        'tags': ['fixture', 'lite'],
        'content': 'Small fixture plan',
        'capacity_limit': None,
        'transfer_enable': 20,
        'speed_limit': None,
        'device_limit': 1,
        'show': True,
        'sell': False,
        'renew': True,
        'reset_traffic_method': None,
        'sort': 20,
        'month_price': 350,
        'quarter_price': None,
        'half_year_price': None,
        'year_price': 3600,
        'two_year_price': None,
        'three_year_price': None,
        'onetime_price': 12000,
        'reset_price': 0,
        'created_at': 1699920100,
        'updated_at': 1699920200,
    },
]

# Fixed native node-management samples. These mirror the native fetch shape:
# compat ids are the stable public identifiers, while UUIDs and policy objects are
# safe placeholders. The fixture never derives or persists nodes from request data.
V2_NODES = [
    {
        'id': 2001,
        'compat_node_id': 2001,
        'uuid': 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',
        'name': 'Fixture Edge Tokyo',
        'type': 'shadowsocks',
        'node_kind': 'shadowsocks',
        'enabled': True,
        'show': True,
        'sort': 10,
        'machine_id': None,
        'parent_id': None,
        'protocol_policy': {'method': 'aes-128-gcm', 'port': 443},
        'route_policy': {'match': 'all', 'egress': 'fixture'},
        'created_at': '2023-11-14 22:00:00+00',
        'updated_at': '2023-11-14 22:05:00+00',
        'updated_unix': 1699999500,
    },
    {
        'id': 2002,
        'compat_node_id': 2002,
        'uuid': 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb',
        'name': 'Fixture Relay Frankfurt',
        'type': 'vless',
        'node_kind': 'vless',
        'enabled': False,
        'show': False,
        'sort': 20,
        'machine_id': 'cccccccc-cccc-4ccc-8ccc-cccccccccccc',
        'parent_id': 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa',
        'protocol_policy': {'security': 'tls', 'port': 8443},
        'route_policy': {'match': 'region:eu', 'egress': 'fixture'},
        'created_at': '2023-11-14 22:01:00+00',
        'updated_at': '2023-11-14 22:06:00+00',
        'updated_unix': 1699999560,
    },
]
V2_NODE_MANAGE_PATHS = (
    '/api/v2/fixture/server/manage/save',
    '/api/v2/fixture/server/manage/update',
    '/api/v2/fixture/server/manage/drop',
)

# ---- selected-user CSV export (POST /user/dumpCSV) -----------------------
# Column order and header text mirror xboard_admin_user_dump_csv in
# src/native/xboard_admin.rs. Every data cell is quoted and any cell that would
# start a spreadsheet formula (=, +, -, @, even after leading whitespace) is
# prefixed with a single quote, so an exported value can never execute.
CSV_COLUMNS = (
    'email',
    'balance_minor',
    'commission_balance_minor',
    'traffic_limit_bytes',
    'traffic_used_bytes',
    'u',
    'd',
    'expired_at',
    'plan',
)
CSV_HEADER = ','.join(CSV_COLUMNS)

# Injection probe appended to the fixed sample so the formula-prefix rule is
# exercised end to end (the raw email begins with '=', the plan name with ' =').
# Placeholder host only; never a real URL.
CSV_INJECTION_PROBE = {
    'email': '=HYPERLINK("http://export-probe.invalid/")',
    'balance': 0,
    'commission_balance': 0,
    'transfer_enable': 0,
    'total_used': 0,
    'u': 0,
    'd': 0,
    'expired_at': None,
    'plan': {'id': None, 'name': ' =1+1'},
}

# Fixed selected rows exported by dumpCSV (the three sample users + probe).
CSV_ROWS = list(V2_USERS) + [CSV_INJECTION_PROBE]

XBOARD_STATS = {
    'todayIncome': 1280,
    'dayIncomeGrowth': 15.8,
    'currentMonthIncome': 28651,
    'monthIncomeGrowth': 12.4,
    'ticketPendingTotal': 8,
    'commissionPendingTotal': 15,
    'currentMonthNewUsers': 156,
    'totalUsers': 3580,
    'activeUsers': 2860,
    'todayTraffic': {'upload': 52428800, 'download': 157286400, 'total': 209715200},
    'monthTraffic': {'upload': 1572864000, 'download': 4718592000, 'total': 6291456000},
}

CAPABILITIES = {
    'runtime': 'rust',
    'database': 'postgresql',
    'api_namespace': '/api/v1',
    'legacy_xboard_compatibility': True,
    'features': {
        'users': {'read': True, 'write': True},
        'plans': {'read': True, 'write': True},
        'subscriptions': {'read': True, 'write': True},
        'orders': {'read': True, 'write': True},
        'nodes': {'read': True, 'write': True},
        'traffic': {'read': True, 'write': False},
        'certificates': {'read': True, 'write': False},
        'audit': {'read': True, 'write': False},
    },
    'bounded_page_limit': 200,
    'node_report_key_required': True,
}

_SCHEMA_COLUMNS = [
    {'table': 'users', 'column': 'id', 'data_type': 'uuid', 'udt': 'uuid',
     'nullable': False, 'position': 1},
    {'table': 'users', 'column': 'email', 'data_type': 'text', 'udt': 'text',
     'nullable': False, 'position': 2},
    {'table': 'users', 'column': 'created_at', 'data_type': 'timestamp with time zone',
     'udt': 'timestamptz', 'nullable': False, 'position': 3},
    {'table': 'admin_accounts', 'column': 'id', 'data_type': 'bigint', 'udt': 'int8',
     'nullable': False, 'position': 1},
    {'table': 'admin_accounts', 'column': 'email', 'data_type': 'text', 'udt': 'text',
     'nullable': False, 'position': 2},
    {'table': 'admin_accounts', 'column': 'display_name', 'data_type': 'text',
     'udt': 'text', 'nullable': True, 'position': 3},
    {'table': 'admin_audit_events', 'column': 'id', 'data_type': 'bigint',
     'udt': 'int8', 'nullable': False, 'position': 1},
    {'table': 'admin_audit_events', 'column': 'action', 'data_type': 'text',
     'udt': 'text', 'nullable': False, 'position': 2},
    {'table': 'admin_audit_events', 'column': 'actor_admin_id', 'data_type': 'bigint',
     'udt': 'int8', 'nullable': True, 'position': 3},
    {'table': 'admin_audit_events', 'column': 'created_at',
     'data_type': 'timestamp with time zone', 'udt': 'timestamptz',
     'nullable': False, 'position': 4},
]

SCHEMA = {
    'schema': 'public',
    'table_count': len({c['table'] for c in _SCHEMA_COLUMNS}),
    'column_count': len(_SCHEMA_COLUMNS),
    'truncated': False,
    'columns': _SCHEMA_COLUMNS,
}


def _audit_event(event_id, request_id, action, resource_type, resource_id,
                 outcome, created_at, details):
    return {
        'id': event_id,
        'request_id': request_id,
        'actor_admin_id': FIXTURE_ADMIN_ID,
        'action': action,
        'resource_type': resource_type,
        'resource_id': resource_id,
        'outcome': outcome,
        'details': details,
        'created_at': created_at,
    }


# Reverse-order audit pages keyed by the incoming cursor ('' = first page). The
# first page's next_cursor is 42, so cursor=42 returns page two. Details are
# already redacted: no passwords, tokens or private keys.
AUDIT_PAGES = {
    '': {'items': [
        _audit_event(43, 'req-000043', 'admin.login', 'admin_session', '1', 'success',
                     '2023-11-14 22:00:00+00', {'result': 'ok'}),
        _audit_event(42, 'req-000042', 'node.member.create', 'node_member', '3', 'success',
                     '2023-11-14 21:50:00+00', {'endpoint_host': 'node-a.example.test'}),
    ], 'next_cursor': 42},
    '42': {'items': [
        _audit_event(41, 'req-000041', 'user.status.update', 'user', '7', 'success',
                     '2023-11-14 21:40:00+00', {'banned': True}),
        _audit_event(40, 'req-000040', 'order.action', 'order', '9', 'success',
                     '2023-11-14 21:30:00+00', {'action': 'paid'}),
    ], 'next_cursor': 40},
    '40': {'items': [
        _audit_event(39, 'req-000039', 'plan.upsert', 'plan', '2', 'success',
                     '2023-11-14 21:20:00+00', {'plan': 'standard'}),
        _audit_event(38, 'req-000038', 'admin.logout', 'admin_session', '1', 'success',
                     '2023-11-14 21:10:00+00', {'result': 'ok'}),
    ], 'next_cursor': None},
}


def _flag(query, name):
    """True when a query switch is present and truthy (e.g. ?degraded=1)."""
    values = query.get(name)
    return bool(values) and values[0].lower() in ('1', 'true', 'yes', 'on')


def _page_int(query, name, default, maximum=None):
    """Parse a positive integer query value, falling back to `default`."""
    raw = (query.get(name) or [''])[0].strip()
    try:
        value = int(raw)
    except (TypeError, ValueError):
        return default
    if value < 1:
        return default
    return min(value, maximum) if maximum is not None else value


def sanitize_csv_field(value):
    """Prefix a cell that would start a spreadsheet formula.

    Mirrors sanitize_csv_field in src/native/admin_console.rs: leading whitespace
    is ignored, and a value whose first non-space character is =, +, - or @ gets
    a single-quote prefix so the spreadsheet treats it as text.
    """
    if value.lstrip()[:1] in ('=', '+', '-', '@'):
        return "'" + value
    return value


def csv_safe(value):
    """Quote a CSV cell the way the native export does (sanitize + double quotes)."""
    return '"' + sanitize_csv_field(value).replace('"', '""') + '"'


def _csv_scalar(value):
    """serde_json Value::to_string shape for the numeric/null export columns."""
    return json.dumps(value, ensure_ascii=False)


def _csv_plan_name(row):
    name = (row.get('plan') or {}).get('name')
    return name if isinstance(name, str) else '无订阅'


def build_dump_csv():
    """Fixed selected-user CSV export: UTF-8 BOM + header + CRLF rows.

    Deterministic and independent of the request body (which is drained): the
    rows are the fixed sample plus the formula-injection probe.
    """
    lines = ['\ufeff' + CSV_HEADER]
    for row in CSV_ROWS:
        cells = (
            row.get('email') or '',
            _csv_scalar(row.get('balance')),
            _csv_scalar(row.get('commission_balance')),
            _csv_scalar(row.get('transfer_enable')),
            _csv_scalar(row.get('total_used')),
            _csv_scalar(row.get('u')),
            _csv_scalar(row.get('d')),
            _csv_scalar(row.get('expired_at')),
            _csv_plan_name(row),
        )
        lines.append(','.join(csv_safe(cell) for cell in cells))
    return '\r\n'.join(lines) + '\r\n'


class FixtureServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, address, handler=None):
        # Accept both FixtureServer(addr) and FixtureServer(addr, Handler).
        super().__init__(address, handler or Handler)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        # Request line only (method + path). Query strings, the Authorization
        # header and request bodies are never logged.
        parts = str(args[0]).split(' ') if args else []
        method = parts[0] if parts else (self.command or '?')
        path = urlsplit(parts[1]).path if len(parts) > 1 else (self.path or '?')
        status = str(args[1]) if len(args) > 1 else '?'
        sys.stderr.write('[fixture] %s %s -> %s\n' % (method, path, status))

    # ---- response helpers -------------------------------------------------

    def _json(self, payload, status=200):
        body = json.dumps(payload, ensure_ascii=False, separators=(',', ':')).encode('utf-8')
        self.send_response(status)
        self.send_header('Content-Type', 'application/json; charset=utf-8')
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        self.send_header('Content-Security-Policy', "default-src 'none'; frame-ancestors 'none'")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (ConnectionError, OSError):
            pass  # client went away; nothing else to do

    def _error(self, code):
        self._json({'error': code}, ERROR_STATUS.get(code, 500))

    def _csv(self, text):
        """Raw CSV attachment response (mirrors the native dumpCSV export)."""
        body = text.encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'text/csv; charset=utf-8')
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Content-Disposition', 'attachment; filename=users.csv')
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        self.send_header('Content-Security-Policy', "default-src 'none'; frame-ancestors 'none'")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (ConnectionError, OSError):
            pass  # client went away; nothing else to do

    def _drain_body(self):
        """Drain and discard every declared request body without retaining it."""
        raw = self.headers.get('Content-Length')
        if raw is None:
            return
        try:
            remaining = int(raw.strip())
        except ValueError:
            return
        if remaining <= 0:
            return
        try:
            while remaining:
                chunk = self.rfile.read(min(remaining, MAX_BODY_BYTES))
                if not chunk:
                    break
                remaining -= len(chunk)
        except OSError:
            pass

    # ---- auth / shapes ----------------------------------------------------

    def _authenticate(self):
        """Return (identity, error_code); owner resolves to (identity, None)."""
        scheme, _, token = (self.headers.get('Authorization') or '').partition(' ')
        if scheme.lower() != 'bearer':
            return None, 'unauthorized'
        token = token.strip()
        if token == OWNER_TOKEN:
            return 'owner', None
        if token == NON_OWNER_TOKEN:
            # Native v1 require_admin is owner-only; non-owner sessions are
            # indistinguishable from invalid admin sessions at this boundary.
            return None, 'unauthorized'
        if token == EXPIRED_TOKEN:
            return None, 'unauthorized'
        return None, 'unauthorized'

    def _session(self):
        return {
            'token': OWNER_TOKEN,
            'token_type': 'Bearer',
            'expires_in': SESSION_TTL_SECONDS,
            'admin_id': FIXTURE_ADMIN_ID,
        }

    def _profile(self):
        return {
            'id': FIXTURE_ADMIN_ID,
            'email': FIXTURE_ADMIN_EMAIL,
            'display_name': FIXTURE_ADMIN_DISPLAY_NAME,
            'roles': list(FIXTURE_ADMIN_ROLES),
        }

    def _summary(self, degraded):
        # Exact AdminSummary shape. Degraded/shadow is a stale snapshot: null
        # timestamps and zeroed live counters, never extra keys.
        return {
            'generated_at': None if degraded else FIXTURE_GENERATED_AT,
            'users': {'total': 12, 'admins': 2},
            'subscriptions': {'active_or_pending': 5},
            'plans': {'active': 4},
            'orders': {'total': 3},
            'fabric': {
                'logical_nodes': 2,
                'members': 3,
                'online_members': 0 if degraded else 2,
                'online_sessions': 0 if degraded else 4,
                'online_users': 0 if degraded else 3,
            },
            'traffic': {
                'batches': 0 if degraded else 7,
                'ledger_entries': 0 if degraded else 9,
                'up_bytes': 0 if degraded else 1048576,
                'down_bytes': 0 if degraded else 4194304,
                'last_batch_at': None if degraded else FIXTURE_LAST_BATCH_AT,
            },
            'legacy_samples': {'traffic': 10, 'machine_load': 6},
        }

    def _audit_page(self, cursor):
        page = AUDIT_PAGES.get(cursor, {'items': [], 'next_cursor': None})
        return {'items': page['items'], 'next_cursor': page['next_cursor'],
                'limit': AUDIT_PAGE_SIZE}

    def _passport(self, data):
        # XBoard v2 passport envelope (see src/native/passport.rs passport_ok).
        return {'status': 'success', 'message': '操作成功', 'data': data, 'error': None}

    def _user_fetch(self, query):
        # Stable, deterministic page over the fixed V2_USERS sample.
        page = _page_int(query, 'current', 1)
        size = _page_int(query, 'pageSize', 10, maximum=200)
        search = (query.get('search') or [''])[0].strip().lower()
        rows = V2_USERS
        if search:
            rows = [row for row in rows if search in row['email'].lower()]
        start = (page - 1) * size
        return self._passport({
            'data': rows[start:start + size],
            'total': len(rows),
            'current': page,
            'pageSize': size,
        })

    def _user_history(self, query):
        # Fixed empty history page. The user selector is accepted for contract
        # compatibility but is never reflected in the response.
        page = _page_int(query, 'current', 1)
        size = _page_int(query, 'pageSize', 20, maximum=200)
        return self._passport({
            'data': [],
            'total': 0,
            'current': page,
            'pageSize': size,
        })

    # ---- HTTP handlers ----------------------------------------------------

    def do_GET(self):
        parts = urlsplit(self.path)
        path = parts.path
        query = parse_qs(parts.query)
        try:
            # Drain unexpected GET bodies before auth/routing to keep loopback
            # clients from leaving unread bytes on the connection.
            self._drain_body()
            if path.startswith('/api/v2/'):
                _, err = self._authenticate()
                if err is not None:
                    return self._error(err)
                if path.endswith('/stat/getStats'):
                    return self._json({'data': XBOARD_STATS})
                if path.endswith('/stat/getOverride'):
                    return self._json({'data': XBOARD_STATS})
                if path.endswith('/stat/getOrder'):
                    return self._json({'code': 0, 'message': 'success', 'data': {'list': [
                        {'date': '2026-10-14', 'paid_total': 760, 'paid_count': 1, 'commission_total': 80, 'commission_count': 1},
                        {'date': '2026-10-15', 'paid_total': 940, 'paid_count': 1, 'commission_total': 110, 'commission_count': 1},
                        {'date': '2026-10-16', 'paid_total': 1280, 'paid_count': 1, 'commission_total': 150, 'commission_count': 1},
                    ], 'summary': {'paid_total': 2980, 'paid_count': 3, 'commission_total': 340, 'commission_count': 3, 'avg_paid_amount': 993.33, 'commission_rate': 11.41}}})
                if path.endswith('/plan/fetch'):
                    if _flag(query, 'unavailable'):
                        return self._error('database_unavailable')
                    return self._json(self._passport(list(V2_PLANS)))
                if path.endswith('/server/manage/fetch'):
                    if _flag(query, 'unavailable'):
                        return self._error('database_unavailable')
                    return self._json({'data': V2_NODES})
                if path.endswith('/user/fetch'):
                    if _flag(query, 'unavailable'):
                        return self._error('database_unavailable')
                    return self._json(self._user_fetch(query))
                if path.endswith('/user/history'):
                    if _flag(query, 'unavailable'):
                        return self._error('database_unavailable')
                    return self._json(self._user_history(query))
                return self._error('not_found')
            if path in ADMIN_GET_PATHS:
                _, err = self._authenticate()
                if err is not None:
                    return self._error(err)
                if _flag(query, 'unavailable'):
                    return self._error('database_unavailable')
                if path == '/api/v1/admin/me':
                    return self._json(self._profile())
                if path == '/api/v1/admin/summary':
                    return self._json(self._summary(_flag(query, 'degraded')))
                if path == '/api/v1/admin/capabilities':
                    return self._json(CAPABILITIES)
                if path == '/api/v1/admin/schema':
                    return self._json(SCHEMA)
                if path == '/api/v1/admin/audit':
                    cursor = (query.get('cursor') or [''])[0]
                    return self._json(self._audit_page(cursor))
            if path in ADMIN_POST_PATHS:
                return self._error('method_not_allowed')
            return self._error('not_found')
        except Exception:
            self._error('internal_error')

    def do_POST(self):
        parts = urlsplit(self.path)
        path = parts.path
        query = parse_qs(parts.query)
        try:
            # Every POST body is drained before routing/authentication and is
            # discarded, never logged, stored or echoed.
            self._drain_body()
            if path.startswith('/api/v2/'):
                _, err = self._authenticate()
                if err is not None:
                    return self._error(err)
                if _flag(query, 'unavailable'):
                    return self._error('database_unavailable')
                if path.endswith('/plan/save'):
                    return self._json(self._passport(True))
                if path.endswith('/plan/update'):
                    return self._json(self._passport(True))
                if path.endswith('/server/manage/save'):
                    return self._json(self._passport(True))
                if path.endswith('/server/manage/update'):
                    return self._json(self._passport(True))
                if path.endswith('/server/manage/drop'):
                    return self._json(self._passport(True))
                if path.endswith('/user/ban'):
                    return self._json(self._passport({'updated': 1, 'scope': 'selected'}))
                if path.endswith('/user/resetTraffic'):
                    return self._json(self._passport({'updated': 1, 'scope': 'selected'}))
                if path.endswith('/user/batchUpdate'):
                    # Selected-scope batch patch: fixed {updated, scope} envelope,
                    # identical for every body (the request is drained, never
                    # persisted or echoed).
                    return self._json(self._passport({'updated': 1, 'scope': 'selected'}))
                if path.endswith('/user/batchDelete'):
                    # Selected-scope batch delete: same stable shape as batchUpdate.
                    return self._json(self._passport({'updated': 1, 'scope': 'selected'}))
                if path.endswith('/user/setInviteUser'):
                    # Invite assignment is a fixed success shape; the body is
                    # drained above and never affects or appears in the result.
                    return self._json(self._passport(True))
                if path.endswith('/user/resetSecret'):
                    return self._json(self._passport({'id': FIXTURE_USER_NATIVE_ID,
                                                      'uuid': FIXTURE_RESET_SECRET_UUID}))
                if path.endswith('/user/save'):
                    # Create/upsert result: compat_user_id, native uuid, count.
                    return self._json(self._passport({
                        'id': FIXTURE_USER_COMPAT_ID,
                        'native_id': FIXTURE_USER_NATIVE_ID,
                        'updated': 1,
                    }))
                if path.endswith('/user/update'):
                    # The v2 admin update handler returns a bare boolean.
                    return self._json(self._passport(True))
                if path.endswith('/user/dumpCSV'):
                    # Selected-user CSV export: fixed raw attachment, independent
                    # of the drained body (the request is never persisted/echoed).
                    return self._csv(build_dump_csv())
                return self._error('not_found')
            if path == '/api/v1/admin/login':
                if _flag(query, 'unavailable'):
                    return self._error('database_unavailable')
                return self._json(self._session())
            if path == '/api/v1/admin/logout':
                _, err = self._authenticate()
                if err is not None:
                    return self._error(err)
                if _flag(query, 'unavailable'):
                    return self._error('database_unavailable')
                return self._json({'revoked': True})
            if path in ADMIN_GET_PATHS:
                return self._error('method_not_allowed')
            return self._error('not_found')
        except Exception:
            self._error('internal_error')


def main():
    parser = argparse.ArgumentParser(
        description='7Board native admin API loopback fixture (acceptance mock)')
    parser.add_argument('--port', type=int, default=0,
                        help='TCP port to bind on 127.0.0.1 (default 0 = ephemeral)')
    args = parser.parse_args()
    server = FixtureServer(('127.0.0.1', args.port))
    print(json.dumps({'url': 'http://127.0.0.1:%d' % server.server_port,
                      'kind': 'sevenboard-admin-api-loopback-fixture'}), flush=True)
    try:
        server.serve_forever()
    finally:
        server.server_close()


if __name__ == '__main__':
    main()
