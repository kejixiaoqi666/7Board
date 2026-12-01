"""7Board commerce acceptance fixture (loopback only, minimal).

Standalone /api/v1 fixture for the user commerce flow (plans, coupons,
orders, payment methods, checkout, logout). Unlike ui_dashboard_fixture it
serves no HTML and reuses no other fixture: it is a self-contained mock that
answers only the fixed endpoints below. Loopback only (127.0.0.1), standard
library only, no outbound traffic, no secrets; request bodies, query strings,
Authorization values and idempotency keys are never logged, stored or echoed.

Acceptance envelope (7Board native, same shape as the dashboard candidate
side; see xboard_success / xboard_failure in src/legacy_xboard_main.rs):
  success -> {"status": "success", "message": "Success", "data": ..., "error": null}
  fail    -> {"status": "fail", "message": <message>, "data": null, "error": null} + HTTP status
  auth    -> 401 {"error": "missing bearer token" | "invalid or expired session"}
  logout  -> bare {"revoked": true}
  checkout -> bare {"type": 0, "data": <isolated prompt>} (no envelope)

Authorization: every /api/v1 business endpoint requires the exact fixture-only
value `Authorization: Bearer fixture-commerce-session`. Absent, malformed or
any other value is rejected with 401. /api/v1/auth/logout is the one exception
(mirrors ui_dashboard_fixture: unconditionally {"revoked": true}).

Endpoints:
  GET  /api/v1/user/plan/fetch         list, or ?id=1 single plan
  GET  /api/v1/user/order/fetch        list (optional ?status= filter)
  GET  /api/v1/user/order/detail       ?trade_no= single order
  GET  /api/v1/user/order/check        ?trade_no= status int 0..4
  GET  /api/v1/user/order/getPaymentMethod
  POST /api/v1/user/coupon/check       {"code", "plan_id"?, "period"?}
  POST /api/v1/user/order/save         {"plan_id", "period", "coupon_code"?};
                                       idempotency-key request header supported
  POST /api/v1/user/order/cancel       {"trade_no"}
  POST /api/v1/user/order/checkout     {"trade_no", "method"?} -> bare
                                       {"type": 0, "data": prompt}, never a URL
  POST /api/v1/auth/logout             -> bare {"revoked": true}

Order state machine (one fixed fixture order, trade_no FT...):
  save -> status 0 (pending), cancel -> 2, /__fixture_order_status -> any 0..4.
  order/check reflects the current status ("0 -> controllable state").

Fixture control (loopback harness only, no auth, never a real business API):
  GET  /__fixture_stats               {"requests": [[method, path], ...],
                                       "order": <current order>, "bound": ...}
  POST /__fixture_order_status         {"status": 0..4} sets current order status
  POST /__fixture_stop                 stop the server (same as the other
                                       acceptance fixtures)

Unknown /api/v1 paths: GET -> 404, POST -> 405; a known business path with the
wrong method -> 405. Every request is recorded strictly as (method, path)
pairs; query strings and bodies are stripped before recording.
"""
import argparse
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

# --- fictional fixture values (never sensitive, never reused) -----------------

AUTH_VALUE = 'Bearer fixture-commerce-session'
TRADE_NO = 'FT202610150001'
COUPON_CODE = 'FIXTURE-10'
CHECKOUT_PROMPT = ('7Board fixture checkout: type 0 隔离提示（不发起真实支付、'
                   '不打开任何地址、不外联；data 不含 URL）。')
NOW = 1700000000

# --- fixture payloads (field shapes match the 7Board SDK types) ---------------

FIXTURE_PLAN = {
    'id': 1,
    'name': '标准套餐',
    'tags': ['fixture'],
    'content': '7Board fixture plan 标准套餐',
    'capacity_limit': None,
    'transfer_enable': 100,  # backend contract is GiB, not bytes
    'speed_limit': None,
    'device_limit': None,
    'show': True,
    'sell': True,
    'renew': True,
    'reset_traffic_method': None,
    'sort': 0,
    'created_at': NOW,
    'updated_at': NOW,
    # all prices in integer cents (minor units)
    'month_price': 1000,
    'quarter_price': 2800,
    'half_year_price': 5400,
    'year_price': 10000,
    'two_year_price': None,
    'three_year_price': None,
    'onetime_price': None,
    'reset_price': None,
}

FIXTURE_PAYMENTS = [
    {'id': 1, 'name': 'Fixture 余额', 'payment': 'Balance', 'icon': None,
     'handling_fee_fixed': 0, 'handling_fee_percent': 1.25},
    {'id': 2, 'name': 'Fixture 手动', 'payment': 'Manual', 'icon': None,
     'handling_fee_fixed': 0, 'handling_fee_percent': 0},
]

FIXTURE_COUPON = {
    'id': 1,
    'code': COUPON_CODE,
    'name': 'Fixture 满减券',
    'type': 2,
    'value': 10,
    'show': True,
    'limit_use': None,
    'limit_use_with_user': None,
    'limit_plan_ids': ['1'],
    'limit_period': None,
    'started_at': None,
    'ended_at': None,
}

FIXTURE_ORDER_BASE = {
    'id': 1,
    'plan_id': 1,
    'coupon_id': None,
    'type': 1,
    'period': 'month_price',
    'trade_no': TRADE_NO,
    'callback_no': None,
    'total_amount': 1000,
    'discount_amount': 0,
    'surplus_amount': 0,
    'refund_amount': 0,
    'balance_amount': 0,
    'status': 0,
    'paid_at': None,
    'created_at': NOW,
    'updated_at': NOW,
    'plan': FIXTURE_PLAN,
    'invite_user_id': None,
    'commission_status': 0,
    'commission_balance': 0,
    'actual_commission_balance': 0,
}

# --- route spaces -------------------------------------------------------------

BUSINESS_GET = frozenset({
    '/api/v1/user/plan/fetch',
    '/api/v1/user/order/fetch',
    '/api/v1/user/order/detail',
    '/api/v1/user/order/check',
    '/api/v1/user/order/getPaymentMethod',
})

BUSINESS_POST = frozenset({
    '/api/v1/user/coupon/check',
    '/api/v1/user/order/save',
    '/api/v1/user/order/cancel',
    '/api/v1/user/order/checkout',
})

LOGOUT_PATH = '/api/v1/auth/logout'

# 7Board period aliases (see period_alias / legacy_period in the backend).
_PERIOD_ALIASES = {
    'month': 'monthly', 'monthly': 'monthly', 'month_price': 'monthly',
    'quarter': 'quarterly', 'quarterly': 'quarterly', 'quarter_price': 'quarterly',
    'half_year': 'half_yearly', 'half_yearly': 'half_yearly',
    'half-yearly': 'half_yearly', 'half_year_price': 'half_yearly',
    'year': 'yearly', 'yearly': 'yearly', 'year_price': 'yearly',
    'onetime': 'onetime', 'onetime_price': 'onetime', 'one_time': 'onetime',
    'reset': 'reset_traffic', 'reset_traffic': 'reset_traffic',
}
AVAILABLE_PERIODS = frozenset({'monthly', 'quarterly', 'half_yearly', 'yearly'})
_LEGACY_PERIOD = {'monthly': 'month_price', 'quarterly': 'quarter_price',
                  'half_yearly': 'half_year_price', 'yearly': 'year_price'}

INITIAL_STATUS = {'pending': 0, 'paid': 3, 'cancelled': 2}


def period_alias(period):
    return _PERIOD_ALIASES.get(period.strip().lower())


# --- envelope helpers ---------------------------------------------------------

def _success(data):
    return {'status': 'success', 'message': 'Success', 'data': data, 'error': None}


def _fail(status, message):
    return {'status': 'fail', 'message': message, 'data': None, 'error': None}


# --- handler ------------------------------------------------------------------

class CommerceHandler(BaseHTTPRequestHandler):
    """Loopback-only fixture for the /api/v1 user commerce endpoints.

    Requests are recorded strictly as (METHOD, path) pairs on
    ``self.server.requests``; nothing else (query, body, headers) is logged.
    """

    def do_GET(self):
        path = urlsplit(self.path).path
        if path == '/__fixture_stats':
            return self._send_json(self._stats())
        if path in BUSINESS_GET:
            return self._handle_business_get(path)
        if path.startswith('/api/v1/'):
            # A known POST-only path is a method mismatch (405); an unknown
            # /api/v1 path is 404. Either way never a success envelope.
            if path in BUSINESS_POST or path == LOGOUT_PATH:
                return self._send_json(_fail(405, 'method_not_allowed'), 405)
            return self._send_json(_fail(404, 'not_found'), 404)
        self._send_json(_fail(404, 'not_found'), 404)

    def do_OPTIONS(self):
        path = urlsplit(self.path).path
        if path.startswith('/api/v1/'):
            self._send_json({}, 200)
            return
        self._send_json(_fail(405, 'method_not_allowed'), 405)

    def do_POST(self):
        path = urlsplit(self.path).path
        if path == '/__fixture_stop':
            try:
                self._send_json({'stopped': True})
            finally:
                # The shutdown thread must start even if writing fails.
                threading.Thread(target=self.server.shutdown, daemon=True).start()
            return
        if path == '/__fixture_order_status':
            return self._order_status_control()
        if path == LOGOUT_PATH:
            return self._send_json({'revoked': True})
        if path in BUSINESS_POST:
            return self._handle_business_post(path)
        if path.startswith('/api/v1/'):
            # Known GET-only path -> 405; unknown /api/v1 POST -> 405 too.
            return self._send_json(_fail(405, 'method_not_allowed'), 405)
        self._send_json(_fail(405, 'method_not_allowed'), 405)

    # --- plumbing ------------------------------------------------------------

    def log_message(self, fmt, *args):
        """Strictly record (METHOD, path). The requestline's query string is
        stripped; bodies and headers are never logged or stored."""
        if args and isinstance(args[0], str) and args[0].startswith(('GET ', 'POST ', 'OPTIONS ')):
            parts = args[0].split()
            if len(parts) >= 2:
                method = parts[0].upper()
                path = urlsplit(parts[1]).path
                self.server.requests.append((method, path))

    def _send_json(self, payload, status=200):
        body = json.dumps(payload, ensure_ascii=False, separators=(',', ':')).encode('utf-8')
        try:
            self.send_response(status)
            self.send_header('Content-Type', 'application/json; charset=utf-8')
            origin = self.headers.get('Origin', '')
            if origin.startswith('http://127.0.0.1:'):
                self.send_header('Access-Control-Allow-Origin', origin)
            self.send_header('Access-Control-Allow-Headers', 'Content-Type, Authorization, idempotency-key')
            self.send_header('Access-Control-Allow-Methods', 'GET, POST, OPTIONS')
            self.send_header('Content-Length', str(len(body)))
            self.send_header('Cache-Control', 'no-store')
            self.send_header('X-Content-Type-Options', 'nosniff')
            self.end_headers()
            self.wfile.write(body)
        except (ConnectionError, OSError):
            pass  # client went away

    def _read_body(self):
        length = self.headers.get('Content-Length')
        if not length:
            return None
        try:
            n = int(length)
            if n < 0 or n > 1 << 20:
                return None
            return self.rfile.read(n)
        except (ValueError, OSError):
            return None

    def _read_json_dict(self):
        raw = self._read_body()
        if not raw or not raw.strip():
            return None
        try:
            value = json.loads(raw.decode('utf-8'))
        except (ValueError, UnicodeDecodeError):
            return None
        return value if isinstance(value, dict) else None

    def _query_param(self, name):
        values = parse_qs(urlsplit(self.path).query).get(name)
        return values[0] if values else None

    def _require_auth(self):
        auth = self.headers.get('Authorization')
        if auth is None:
            return 'missing bearer token'
        if auth != AUTH_VALUE:
            return 'invalid or expired session'
        return None

    def _current_order(self):
        state = self.server.orders[TRADE_NO]
        order = dict(FIXTURE_ORDER_BASE)
        order.update({'status': state['status'], 'paid_at': state['paid_at'],
                      'period': state['period']})
        return order

    def _set_order_status(self, status):
        state = self.server.orders[TRADE_NO]
        state['status'] = status
        state['paid_at'] = NOW if status == 3 else None

    def _reset_order_pending(self, period='month'):
        state = self.server.orders[TRADE_NO]
        state.update({'status': 0, 'paid_at': None, 'period': period})

    def _stats(self):
        return {
            'requests': [list(entry) for entry in self.server.requests],
            'order': self._current_order(),
            'bound': '127.0.0.1:%d' % self.server.server_port,
        }

    # --- business GET ---------------------------------------------------------

    def _handle_business_get(self, path):
        error = self._require_auth()
        if error is not None:
            return self._send_json({'error': error}, 401)

        if path == '/api/v1/user/plan/fetch':
            raw_id = self._query_param('id')
            if raw_id is not None:
                try:
                    plan_id = int(raw_id)
                except ValueError:
                    return self._send_json(_fail(404, 'plan_not_found'), 404)
                if plan_id == 1:
                    return self._send_json(_success(dict(FIXTURE_PLAN)))
                return self._send_json(_fail(404, 'plan_not_found'), 404)
            return self._send_json(_success([dict(FIXTURE_PLAN)]))

        if path == '/api/v1/user/order/fetch':
            orders = [self._current_order()]
            raw_status = self._query_param('status')
            if raw_status is not None:
                try:
                    orders = [o for o in orders if o['status'] == int(raw_status)]
                except ValueError:
                    orders = []
            return self._send_json(_success(orders))

        if path in ('/api/v1/user/order/detail', '/api/v1/user/order/check'):
            trade_no = self._query_param('trade_no')
            if trade_no is None or not trade_no.strip():
                return self._send_json(_fail(422, 'trade_no_required'), 422)
            if trade_no.strip() != TRADE_NO:
                return self._send_json(_fail(400, 'order_not_found'), 400)
            if path.endswith('/check'):
                return self._send_json(_success(self.server.orders[TRADE_NO]['status']))
            return self._send_json(_success(self._current_order()))

        if path == '/api/v1/user/order/getPaymentMethod':
            return self._send_json(_success(FIXTURE_PAYMENTS))

        self._send_json(_fail(404, 'not_found'), 404)

    # --- business POST --------------------------------------------------------

    def _handle_business_post(self, path):
        error = self._require_auth()
        if error is not None:
            return self._send_json({'error': error}, 401)

        if path == '/api/v1/user/coupon/check':
            body = self._read_json_dict()
            if body is None or not isinstance(body.get('code'), str) or not body.get('code').strip():
                return self._send_json(_fail(422, 'coupon_empty'), 422)
            if body['code'].strip() != COUPON_CODE:
                return self._send_json(_fail(400, 'coupon_invalid'), 400)
            return self._send_json(_success(dict(FIXTURE_COUPON)))

        if path == '/api/v1/user/order/save':
            return self._order_save()

        if path == '/api/v1/user/order/cancel':
            body = self._read_json_dict()
            if body is None:
                return self._send_json(_fail(422, 'invalid_json_body'), 422)
            trade_no = body.get('trade_no')
            if not isinstance(trade_no, str) or not trade_no.strip():
                return self._send_json(_fail(422, 'trade_no_required'), 422)
            if trade_no.strip() != TRADE_NO:
                return self._send_json(_fail(400, 'order_not_found'), 400)
            if self.server.orders[TRADE_NO]['status'] != 0:
                return self._send_json(_fail(400, 'order_not_pending'), 400)
            self._set_order_status(2)
            return self._send_json(_success(True))

        if path == '/api/v1/user/order/checkout':
            body = self._read_json_dict()
            if body is None:
                return self._send_json(_fail(422, 'invalid_json_body'), 422)
            trade_no = body.get('trade_no')
            if not isinstance(trade_no, str) or not trade_no.strip():
                return self._send_json(_fail(422, 'trade_no_required'), 422)
            if trade_no.strip() != TRADE_NO:
                return self._send_json(_fail(400, 'order_not_found'), 400)
            method = body.get('method')
            if method is not None and (type(method) is not int or isinstance(method, bool)):
                return self._send_json(_fail(422, 'method_invalid'), 422)
            # Isolated type-0 prompt only: never a URL, never an outbound call.
            return self._send_json({'type': 0, 'data': CHECKOUT_PROMPT})

        self._send_json(_fail(405, 'method_not_allowed'), 405)

    def _order_save(self):
        body = self._read_json_dict()
        if body is None:
            return self._send_json(_fail(422, 'invalid_json_body'), 422)

        plan_id = body.get('plan_id')
        if plan_id is None:
            return self._send_json(_fail(422, 'plan_id_required'), 422)
        if type(plan_id) is not int or isinstance(plan_id, bool):
            return self._send_json(_fail(422, 'plan_id_invalid'), 422)
        if plan_id != 1:
            return self._send_json(_fail(404, 'plan_not_found'), 404)

        period = body.get('period')
        if not isinstance(period, str) or not period.strip():
            return self._send_json(_fail(400, 'period_invalid'), 400)
        alias = period_alias(period)
        if alias not in AVAILABLE_PERIODS:
            return self._send_json(_fail(422, 'period_not_available'), 422)

        coupon_code = body.get('coupon_code')
        if coupon_code is not None:
            if not isinstance(coupon_code, str):
                return self._send_json(_fail(422, 'coupon_code_invalid'), 422)
            if coupon_code.strip() and coupon_code.strip() != COUPON_CODE:
                return self._send_json(_fail(400, 'coupon_invalid'), 400)

        key = self.headers.get('idempotency-key')
        if key is not None:
            if key in self.server.idempotent:
                # Idempotent replay: the exact previous response (same trade_no).
                return self._send_json(self.server.idempotent[key])
            self.server.idempotent[key] = _success(TRADE_NO)
        self._reset_order_pending(_LEGACY_PERIOD.get(alias, 'month'))
        self._send_json(_success(TRADE_NO))

    def _order_status_control(self):
        body = self._read_json_dict()
        status = body.get('status') if body else None
        if type(status) is not int or isinstance(status, bool) or not 0 <= status <= 4:
            return self._send_json(_fail(422, 'status_invalid'), 422)
        self._set_order_status(status)
        self._send_json({'ok': True, 'status': status})


# --- entry point ---------------------------------------------------------------

def build_server(port=0, scenario='pending'):
    """Create a ready-to-serve CommerceHandler server bound to 127.0.0.1."""
    server = ThreadingHTTPServer(('127.0.0.1', port), CommerceHandler)
    server.scenario = scenario
    status = INITIAL_STATUS[scenario]
    server.orders = {TRADE_NO: {'status': status,
                                'paid_at': NOW if status == 3 else None,
                                'period': 'month'}}
    server.idempotent = {}
    server.requests = []
    return server


def main():
    parser = argparse.ArgumentParser(
        description='7Board commerce loopback fixture: minimal /api/v1 '
                    'user commerce endpoints (acceptance, 127.0.0.1)')
    parser.add_argument('--port', type=int, default=0,
                        help='TCP port on 127.0.0.1 (default 0 = ephemeral)')
    parser.add_argument('--scenario', choices=('pending', 'paid', 'cancelled'),
                        default='pending',
                        help='initial fixture order status (0 pending / 3 paid / 2 cancelled)')
    args = parser.parse_args()

    server = build_server(args.port, args.scenario)
    print(json.dumps({
        'url': 'http://127.0.0.1:%d' % server.server_port,
        'kind': 'ui-commerce-fixture',
        'scenario': args.scenario,
        'auth': AUTH_VALUE,
    }), flush=True)

    try:
        server.serve_forever()
    finally:
        server.server_close()


if __name__ == '__main__':
    main()