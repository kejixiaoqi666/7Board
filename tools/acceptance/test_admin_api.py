"""Local regression tests for the 7Board native admin API loopback fixture.

Starts the fixture in-process on 127.0.0.1 and checks that every payload shape
matches frontends/packages/admin-api/src/index.ts, while covering the auth tiers
(owner / non-owner / expired / missing), the degraded/shadow summary, audit
cursor pagination, the database-unavailable switch and the XBoard v2 admin user
surface (fetch / ban / resetTraffic / resetSecret / save / update / batchUpdate /
batchDelete).

Secret hygiene: this test never prints tokens, passwords, Authorization headers
or secret fields. Token equality is asserted with assertTrue/assertFalse (which
print only the message) so a failing assertion cannot leak a token value, and
the fixture log is scanned with assertFalse for the same reason. The v2 user
fixture tests also cover the fixed setInviteUser success shape and fixed history
pagination envelope, including selector/query and body hygiene.
"""
import csv
import http.client
import importlib.util
import io
import json
from pathlib import Path
import threading
import unittest
from contextlib import redirect_stderr

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location('admin_api_fixture', HERE / 'admin_api_fixture.py')
fixture = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fixture)

ADMIN_GET_PATHS = (
    '/api/v1/admin/me',
    '/api/v1/admin/summary',
    '/api/v1/admin/capabilities',
    '/api/v1/admin/schema',
    '/api/v1/admin/audit',
)

V2_USER_FETCH_PATH = '/api/v2/fixture/user/fetch'
V2_PLAN_FETCH_PATH = '/api/v2/fixture/plan/fetch'
V2_PLAN_WRITE_PATHS = (
    '/api/v2/fixture/plan/save',
    '/api/v2/fixture/plan/update',
)
V2_NODE_FETCH_PATH = '/api/v2/fixture/server/manage/fetch'
V2_NODE_MANAGE_PATHS = (
    '/api/v2/fixture/server/manage/save',
    '/api/v2/fixture/server/manage/update',
    '/api/v2/fixture/server/manage/drop',
)
V2_USER_SET_INVITE_PATH = '/api/v2/fixture/user/setInviteUser'
V2_USER_HISTORY_PATH = '/api/v2/fixture/user/history'
V2_USER_ACTION_PATHS = (
    '/api/v2/fixture/user/ban',
    '/api/v2/fixture/user/resetTraffic',
    '/api/v2/fixture/user/resetSecret',
)
V2_USER_WRITE_PATHS = (
    '/api/v2/fixture/user/save',
    '/api/v2/fixture/user/update',
)
V2_USER_BATCH_PATHS = (
    '/api/v2/fixture/user/batchUpdate',
    '/api/v2/fixture/user/batchDelete',
)
V2_USER_DUMP_CSV_PATH = '/api/v2/fixture/user/dumpCSV'


class AdminApiFixtureTests(unittest.TestCase):
    def setUp(self):
        self.server = fixture.FixtureServer(('127.0.0.1', 0), fixture.Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.thread.join(2)
        self.server.server_close()

    # ---- transport / shape helpers ---------------------------------------

    def _request(self, method, path, token=None, body=None):
        conn = http.client.HTTPConnection('127.0.0.1', self.server.server_port, timeout=3)
        headers = {}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        try:
            conn.request(method, path, body=body, headers=headers)
            resp = conn.getresponse()
            return resp.status, resp.read()
        finally:
            conn.close()

    def _json(self, method, path, token=None, body=None):
        status, raw = self._request(method, path, token=token, body=body)
        return status, (json.loads(raw) if raw else None)

    def _raw(self, method, path, token=None, body=None):
        """Return (status, headers, raw_bytes) for raw-body responses (CSV)."""
        conn = http.client.HTTPConnection('127.0.0.1', self.server.server_port, timeout=3)
        headers = {}
        if token is not None:
            headers['Authorization'] = 'Bearer ' + token
        try:
            conn.request(method, path, body=body, headers=headers)
            resp = conn.getresponse()
            response_headers = {name: value for name, value in resp.getheaders()}
            return resp.status, response_headers, resp.read()
        finally:
            conn.close()

    def _int(self, value, label):
        self.assertTrue(isinstance(value, int) and not isinstance(value, bool),
                        '%s must be an integer' % label)

    def _str(self, value, label):
        self.assertTrue(isinstance(value, str), '%s must be a string' % label)

    def _bool(self, value, label):
        self.assertTrue(isinstance(value, bool), '%s must be a boolean' % label)

    def _str_or_null(self, value, label):
        self.assertTrue(value is None or isinstance(value, str),
                        '%s must be a string or null' % label)

    def _int_or_null(self, value, label):
        self.assertTrue(value is None or (isinstance(value, int) and not isinstance(value, bool)),
                        '%s must be an integer or null' % label)

    # ---- binding ----------------------------------------------------------

    def test_binds_loopback_only(self):
        self.assertEqual(self.server.server_address[0], '127.0.0.1')

    # ---- login ------------------------------------------------------------

    def test_login_returns_admin_session_without_echoing_credentials(self):
        status, payload = self._json(
            'POST', '/api/v1/admin/login',
            body=json.dumps({'email': 'admin@example.test', 'password': 'ignored-placeholder'}))
        self.assertEqual(status, 200)
        self.assertTrue(isinstance(payload.get('token'), str) and payload.get('token'),
                        'login must return a non-empty token string')
        self.assertTrue(payload.get('token') == fixture.OWNER_TOKEN, 'login token mismatch')
        self.assertEqual(payload.get('token_type'), 'Bearer')
        self._int(payload.get('expires_in'), 'expires_in')
        self._int(payload.get('admin_id'), 'admin_id')
        self.assertNotIn('password', payload)
        self.assertNotIn('email', payload)

    # ---- me ---------------------------------------------------------------

    def test_me_profile_shape_and_no_password_material(self):
        status, me = self._json('GET', '/api/v1/admin/me', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self._int(me.get('id'), 'id')
        self._str(me.get('email'), 'email')
        self._str(me.get('display_name'), 'display_name')
        self.assertTrue(isinstance(me.get('roles'), list) and me['roles']
                        and all(isinstance(r, str) for r in me['roles']),
                        'roles must be a non-empty list of strings')
        for key in ('password', 'password_digest', 'password_hash'):
            self.assertNotIn(key, me)

    # ---- summary ----------------------------------------------------------

    def _assert_summary_shape(self, summary):
        self._str_or_null(summary.get('generated_at'), 'generated_at')
        self._int(summary['users'].get('total'), 'users.total')
        self._int(summary['users'].get('admins'), 'users.admins')
        self._int(summary['subscriptions'].get('active_or_pending'),
                  'subscriptions.active_or_pending')
        self._int(summary['plans'].get('active'), 'plans.active')
        self._int(summary['orders'].get('total'), 'orders.total')
        for key in ('logical_nodes', 'members', 'online_members',
                    'online_sessions', 'online_users'):
            self._int(summary['fabric'].get(key), 'fabric.%s' % key)
        for key in ('batches', 'ledger_entries', 'up_bytes', 'down_bytes'):
            self._int(summary['traffic'].get(key), 'traffic.%s' % key)
        self._str_or_null(summary['traffic'].get('last_batch_at'), 'traffic.last_batch_at')
        self._int(summary['legacy_samples'].get('traffic'), 'legacy_samples.traffic')
        self._int(summary['legacy_samples'].get('machine_load'), 'legacy_samples.machine_load')

    def test_summary_shape_and_degraded_stale_snapshot(self):
        status, normal = self._json('GET', '/api/v1/admin/summary', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self._assert_summary_shape(normal)
        self.assertTrue(isinstance(normal['generated_at'], str),
                        'normal snapshot needs a generated_at timestamp')
        self.assertTrue(normal['traffic']['batches'] > 0, 'normal snapshot has live traffic')

        status, degraded = self._json('GET', '/api/v1/admin/summary?degraded=1',
                                      token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self._assert_summary_shape(degraded)
        self.assertIsNone(degraded['generated_at'])
        self.assertIsNone(degraded['traffic']['last_batch_at'])
        self.assertEqual(degraded['traffic']['batches'], 0)
        self.assertEqual(degraded['traffic']['up_bytes'], 0)
        self.assertEqual(degraded['fabric']['online_sessions'], 0)
        self.assertEqual(degraded['fabric']['online_users'], 0)

    # ---- capabilities -----------------------------------------------------

    def test_capabilities_shape(self):
        status, caps = self._json('GET', '/api/v1/admin/capabilities', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self._str(caps.get('runtime'), 'runtime')
        self._str(caps.get('database'), 'database')
        self._str(caps.get('api_namespace'), 'api_namespace')
        self._bool(caps.get('legacy_xboard_compatibility'), 'legacy_xboard_compatibility')
        self._int(caps.get('bounded_page_limit'), 'bounded_page_limit')
        self._bool(caps.get('node_report_key_required'), 'node_report_key_required')
        self.assertTrue(isinstance(caps.get('features'), dict) and caps['features'],
                        'features must be a non-empty object')
        for name, flags in caps['features'].items():
            self.assertTrue(isinstance(flags, dict), 'feature %s must be an object' % name)
            self._bool(flags.get('read'), '%s.read' % name)
            self._bool(flags.get('write'), '%s.write' % name)

    # ---- schema -----------------------------------------------------------

    def test_schema_shape(self):
        status, snap = self._json('GET', '/api/v1/admin/schema', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self._str(snap.get('schema'), 'schema')
        self._int(snap.get('table_count'), 'table_count')
        self._int(snap.get('column_count'), 'column_count')
        self._bool(snap.get('truncated'), 'truncated')
        self.assertTrue(isinstance(snap.get('columns'), list) and snap['columns'],
                        'columns must be a non-empty list')
        self.assertEqual(snap['column_count'], len(snap['columns']))
        for col in snap['columns']:
            self._str(col.get('table'), 'column.table')
            self._str(col.get('column'), 'column.column')
            self._str(col.get('data_type'), 'column.data_type')
            self._str(col.get('udt'), 'column.udt')
            self._bool(col.get('nullable'), 'column.nullable')
            self._int(col.get('position'), 'column.position')

    # ---- audit ------------------------------------------------------------

    def _assert_audit_items(self, page):
        self.assertTrue(isinstance(page.get('items'), list) and page['items'],
                        'items must be a non-empty list')
        for e in page['items']:
            self._int(e.get('id'), 'audit.id')
            self._str_or_null(e.get('request_id'), 'audit.request_id')
            self._int_or_null(e.get('actor_admin_id'), 'audit.actor_admin_id')
            self._str(e.get('action'), 'audit.action')
            self._str(e.get('resource_type'), 'audit.resource_type')
            self._str_or_null(e.get('resource_id'), 'audit.resource_id')
            self._str(e.get('outcome'), 'audit.outcome')
            self.assertTrue('details' in e, 'audit.details must be present')
            self._str(e.get('created_at'), 'audit.created_at')

    def test_audit_shape_and_cursor_42_returns_next_page(self):
        status, page1 = self._json('GET', '/api/v1/admin/audit', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self._assert_audit_items(page1)
        self._int(page1.get('next_cursor'), 'next_cursor')
        self.assertEqual(page1['next_cursor'], 42)
        self._int(page1.get('limit'), 'limit')

        status, page2 = self._json('GET', '/api/v1/admin/audit?cursor=42', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self._assert_audit_items(page2)
        self._int(page2.get('next_cursor'), 'next_cursor')
        self.assertEqual(page2['next_cursor'], 40)

        ids1 = [e['id'] for e in page1['items']]
        ids2 = [e['id'] for e in page2['items']]
        self.assertFalse(set(ids1) & set(ids2), 'audit pages must not overlap')

    # ---- auth tiers -------------------------------------------------------

    def test_missing_token_is_401(self):
        status, payload = self._json('GET', '/api/v1/admin/me')
        self.assertEqual(status, 401)
        self.assertEqual(payload, {'error': 'unauthorized'})

    def test_expired_and_unknown_tokens_are_401(self):
        for token in (fixture.EXPIRED_TOKEN, 'not-a-fixture-token'):
            for path in ADMIN_GET_PATHS:
                with self.subTest(path=path):
                    status, payload = self._json('GET', path, token=token)
                    self.assertEqual(status, 401)
                    self.assertEqual(payload, {'error': 'unauthorized'})

    def test_non_owner_token_is_401_at_owner_only_native_boundary(self):
        for path in ADMIN_GET_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('GET', path, token=fixture.NON_OWNER_TOKEN)
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})
        status, payload = self._json('POST', '/api/v1/admin/logout', token=fixture.NON_OWNER_TOKEN)
        self.assertEqual(status, 401)
        self.assertEqual(payload, {'error': 'unauthorized'})

    def test_logout_owner_revokes(self):
        status, payload = self._json('POST', '/api/v1/admin/logout', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(payload, {'revoked': True})

    # ---- database unavailable --------------------------------------------

    def test_unavailable_switch_returns_503(self):
        for path in ADMIN_GET_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('GET', path + '?unavailable=1', token=fixture.OWNER_TOKEN)
                self.assertEqual(status, 503)
                self.assertEqual(payload, {'error': 'database_unavailable'})
        status, payload = self._json('POST', '/api/v1/admin/login?unavailable=1', body=b'{}')
        self.assertEqual(status, 503)
        self.assertEqual(payload, {'error': 'database_unavailable'})

    # ---- XBoard v2 compatibility -----------------------------------------

    def test_xboard_v2_stat_and_business_read_shapes(self):
        status, stats = self._json('GET', '/api/v2/fixture/stat/getStats', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(stats['data']['totalUsers'], 3580)
        self.assertEqual(stats['data']['ticketPendingTotal'], 8)
        status, plans = self._json('GET', V2_PLAN_FETCH_PATH, token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(plans['status'], 'success')
        self.assertEqual(plans['message'], '操作成功')
        self.assertEqual(plans['error'], None)
        self.assertEqual(plans['data'], fixture.V2_PLANS)
        self.assertEqual(len(plans['data']), 2)
        for plan in plans['data']:
            self._int(plan['id'], 'plan.id')
            self.assertIsNone(plan['group_id'])
            self._str(plan['name'], 'plan.name')
            self.assertTrue(isinstance(plan['tags'], list))
            self._str(plan['content'], 'plan.content')
            self.assertTrue(plan['capacity_limit'] is None or isinstance(plan['capacity_limit'], int))
            self._int(plan['transfer_enable'], 'plan.transfer_enable.gib')
            self.assertTrue(plan['transfer_enable'] > 0)
            self.assertTrue(plan['speed_limit'] is None or isinstance(plan['speed_limit'], int))
            self.assertTrue(plan['device_limit'] is None or isinstance(plan['device_limit'], int))
            for key in ('show', 'sell', 'renew'):
                self._bool(plan[key], 'plan.%s' % key)
            self.assertTrue(plan['reset_traffic_method'] is None or isinstance(plan['reset_traffic_method'], int))
            self._int(plan['sort'], 'plan.sort')
            for key in ('month_price', 'quarter_price', 'half_year_price', 'year_price',
                        'two_year_price', 'three_year_price', 'onetime_price', 'reset_price'):
                self.assertTrue(plan[key] is None or (isinstance(plan[key], int) and not isinstance(plan[key], bool)),
                                'plan.%s must be an integer minor price or null' % key)
            self._int(plan['created_at'], 'plan.created_at')
            self._int(plan['updated_at'], 'plan.updated_at')

        status, users = self._json('GET', '/api/v2/fixture/user/fetch?current=2&pageSize=10', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(users['data']['current'], 2)
        status, nodes = self._json('GET', V2_NODE_FETCH_PATH, token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(set(nodes), {'data'})
        self.assertEqual(nodes['data'], fixture.V2_NODES)
        self.assertEqual(len(nodes['data']), 2)
        for node in nodes['data']:
            self._int(node['id'], 'node.id')
            self._int(node['compat_node_id'], 'node.compat_node_id')
            self._str(node['uuid'], 'node.uuid')
            self._str(node['name'], 'node.name')
            self._str(node['type'], 'node.type')
            self._str(node['node_kind'], 'node.node_kind')
            self._bool(node['enabled'], 'node.enabled')
            self._bool(node['show'], 'node.show')
            self._int(node['sort'], 'node.sort')
            self.assertTrue(node['machine_id'] is None or isinstance(node['machine_id'], str))
            self.assertTrue(node['parent_id'] is None or isinstance(node['parent_id'], str))
            self.assertTrue(isinstance(node['protocol_policy'], dict))
            self.assertTrue(isinstance(node['route_policy'], dict))
            self._str(node['created_at'], 'node.created_at')
            self._str(node['updated_at'], 'node.updated_at')
            self._int(node['updated_unix'], 'node.updated_unix')

    def test_v2_plan_fetch_missing_or_bad_token_is_401(self):
        for token in (None, fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                      'not-a-fixture-token'):
            with self.subTest(token=token):
                status, payload = self._json('GET', V2_PLAN_FETCH_PATH, token=token)
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_plan_fetch_unavailable_switch_returns_503(self):
        status, payload = self._json(
            'GET', V2_PLAN_FETCH_PATH + '?unavailable=1', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 503)
        self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_plan_save_and_update_owner_success_are_fixed_true(self):
        bodies = (
            {'name': 'body-plan-marker', 'transfer_enable': 999,
             'month_price': 777, 'secret': 'plan-body-secret-marker'},
            {'id': 1, 'name': 'another-plan-marker', 'prices': {'monthly': 12345}},
            {},
        )
        for path in V2_PLAN_WRITE_PATHS:
            with self.subTest(path=path):
                baseline = None
                for body in bodies:
                    status, payload = self._json(
                        'POST', path + '?query-marker=plan-query-marker',
                        token=fixture.OWNER_TOKEN, body=json.dumps(body).encode())
                    self.assertEqual(status, 200)
                    self.assertEqual(payload, {
                        'status': 'success',
                        'message': '操作成功',
                        'data': True,
                        'error': None,
                    })
                    if baseline is None:
                        baseline = payload
                    else:
                        self.assertEqual(payload, baseline)

    def test_v2_plan_save_and_update_missing_or_bad_token_is_401(self):
        for path in V2_PLAN_WRITE_PATHS:
            with self.subTest(path=path):
                for token in (None, fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                              'not-a-fixture-token'):
                    with self.subTest(token=token):
                        status, payload = self._json(
                            'POST', path, token=token, body=b'{"secret":"ignored"}')
                        self.assertEqual(status, 401)
                        self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_plan_save_and_update_unavailable_switch_returns_503(self):
        for path in V2_PLAN_WRITE_PATHS:
            with self.subTest(path=path):
                status, payload = self._json(
                    'POST', path + '?unavailable=1', token=fixture.OWNER_TOKEN,
                    body=b'{"name":"ignored"}')
                self.assertEqual(status, 503)
                self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_plan_body_query_and_secret_hygiene(self):
        body_marker = 'plan-body-secret-marker'
        query_marker = 'plan-query-secret-marker'
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            status, fetched = self._json(
                'GET', V2_PLAN_FETCH_PATH + '?search=' + query_marker,
                token=fixture.OWNER_TOKEN)
            self.assertEqual(status, 200)
            status, saved = self._json(
                'POST', V2_PLAN_WRITE_PATHS[0] + '?query=' + query_marker,
                token=fixture.OWNER_TOKEN,
                body=json.dumps({'name': body_marker, 'password': body_marker}).encode())
            self.assertEqual(status, 200)
            status, updated = self._json(
                'POST', V2_PLAN_WRITE_PATHS[1] + '?query=' + query_marker,
                token=fixture.OWNER_TOKEN,
                body=json.dumps({'id': body_marker, 'price': body_marker}).encode())
            self.assertEqual(status, 200)

        for payload in (fetched, saved, updated):
            serialized = json.dumps(payload, ensure_ascii=False)
            self.assertNotIn(body_marker, serialized)
            self.assertNotIn(query_marker, serialized)
            self.assertNotIn('password', serialized)
        log = buffer.getvalue()
        for marker in (body_marker, query_marker, fixture.OWNER_TOKEN,
                       'Bearer', 'Authorization'):
            self.assertNotIn(marker, log)
        self.assertIn('GET ' + V2_PLAN_FETCH_PATH, log)
        self.assertIn('POST ' + V2_PLAN_WRITE_PATHS[0], log)
        self.assertIn('POST ' + V2_PLAN_WRITE_PATHS[1], log)
        self.assertNotIn('?query=', log)

    def test_v2_node_manage_owner_success_is_fixed_passport_true(self):
        bodies = (
            {'name': 'new-node', 'type': 'vless', 'uuid': 'node-body-uuid-marker'},
            {'id': 'node-id-marker', 'name': 'changed', 'secret': 'node-body-secret-marker'},
            {},
        )
        for path in V2_NODE_MANAGE_PATHS:
            with self.subTest(path=path):
                baseline = None
                for body in bodies:
                    status, payload = self._json(
                        'POST', path + '?query-marker=node-query-marker',
                        token=fixture.OWNER_TOKEN, body=json.dumps(body).encode())
                    self.assertEqual(status, 200)
                    self.assertEqual(payload, {
                        'status': 'success',
                        'message': '操作成功',
                        'data': True,
                        'error': None,
                    })
                    if baseline is None:
                        baseline = payload
                    else:
                        self.assertEqual(payload, baseline)

    def test_v2_node_fetch_and_manage_missing_or_bad_token_is_401(self):
        for method, paths in (('GET', (V2_NODE_FETCH_PATH,)),
                              ('POST', V2_NODE_MANAGE_PATHS)):
            for path in paths:
                with self.subTest(method=method, path=path):
                    status, payload = self._json(method, path, body=b'{}')
                    self.assertEqual(status, 401)
                    self.assertEqual(payload, {'error': 'unauthorized'})
                    for token in (fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                                  'not-a-fixture-token'):
                        with self.subTest(token=token):
                            status, payload = self._json(method, path, token=token, body=b'{}')
                            self.assertEqual(status, 401)
                            self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_node_fetch_and_manage_unavailable_switch_returns_503(self):
        status, payload = self._json(
            'GET', V2_NODE_FETCH_PATH + '?unavailable=1', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 503)
        self.assertEqual(payload, {'error': 'database_unavailable'})
        for path in V2_NODE_MANAGE_PATHS:
            with self.subTest(path=path):
                status, payload = self._json(
                    'POST', path + '?unavailable=1', token=fixture.OWNER_TOKEN, body=b'{}')
                self.assertEqual(status, 503)
                self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_node_manage_body_query_uuid_and_token_hygiene(self):
        body_marker = 'node-body-secret-marker'
        query_marker = 'node-query-secret-marker'
        uuid_marker = '99999999-9999-4999-8999-999999999999'
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            for path in V2_NODE_MANAGE_PATHS:
                status, payload = self._json(
                    'POST', path + '?query=' + query_marker,
                    token=fixture.OWNER_TOKEN,
                    body=json.dumps({'id': uuid_marker, 'secret': body_marker}).encode())
                self.assertEqual(status, 200)
                self.assertEqual(payload['data'], True)
                serialized = json.dumps(payload)
                self.assertNotIn(body_marker, serialized)
                self.assertNotIn(query_marker, serialized)
                self.assertNotIn(uuid_marker, serialized)
        log = buffer.getvalue()
        for marker in (body_marker, query_marker, uuid_marker,
                       fixture.OWNER_TOKEN, 'Bearer', 'Authorization'):
            self.assertNotIn(marker, log)
        for path in V2_NODE_MANAGE_PATHS:
            self.assertIn('POST ' + path, log)
        self.assertNotIn('?query=', log)

    # ---- XBoard v2 admin user management ---------------------------------

    def _assert_v2_user_row(self, row):
        self._int(row.get('id'), 'user.id')
        self._str(row.get('native_id'), 'user.native_id')
        self._str(row.get('email'), 'user.email')
        self._int(row.get('status'), 'user.status')
        self._bool(row.get('banned'), 'user.banned')
        self._bool(row.get('is_admin'), 'user.is_admin')
        self._bool(row.get('is_staff'), 'user.is_staff')
        self._int(row.get('balance'), 'user.balance')
        self._int(row.get('commission_balance'), 'user.commission_balance')
        self._int(row.get('transfer_enable'), 'user.transfer_enable')
        self._int(row.get('total_used'), 'user.total_used')
        self._int(row.get('u'), 'user.u')
        self._int(row.get('d'), 'user.d')
        self._int_or_null(row.get('expired_at'), 'user.expired_at')
        self._int_or_null(row.get('plan_id'), 'user.plan_id')
        self.assertTrue(isinstance(row.get('plan'), dict), 'user.plan must be an object')
        self._int_or_null(row['plan'].get('id'), 'user.plan.id')
        self._str_or_null(row['plan'].get('name'), 'user.plan.name')
        self.assertTrue(isinstance(row.get('invite_user'), dict),
                        'user.invite_user must be an object')
        self._int_or_null(row['invite_user'].get('id'), 'user.invite_user.id')
        self._str_or_null(row['invite_user'].get('email'), 'user.invite_user.email')
        self._int_or_null(row.get('device_limit'), 'user.device_limit')
        self._int(row.get('speed_limit'), 'user.speed_limit')
        self._int(row.get('created_at'), 'user.created_at')
        self._int(row.get('updated_at'), 'user.updated_at')

    def test_v2_user_fetch_pagination_and_search(self):
        total = len(fixture.V2_USERS)

        status, page = self._json('GET', V2_USER_FETCH_PATH, token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(page.get('status'), 'success')
        self.assertTrue(isinstance(page.get('data'), dict), 'data must be an object')
        self.assertEqual(page['data'].get('total'), total)
        self.assertEqual(page['data'].get('current'), 1)
        self.assertEqual(page['data'].get('pageSize'), 10)
        self.assertEqual(len(page['data'].get('data')), total)
        for row in page['data']['data']:
            self._assert_v2_user_row(row)

        status, first = self._json('GET', V2_USER_FETCH_PATH + '?current=1&pageSize=2',
                                   token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(first['data']['current'], 1)
        self.assertEqual(first['data']['pageSize'], 2)
        self.assertEqual(first['data']['total'], total)
        self.assertEqual(len(first['data']['data']), 2)

        status, second = self._json('GET', V2_USER_FETCH_PATH + '?current=2&pageSize=2',
                                    token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(second['data']['current'], 2)
        self.assertEqual(len(second['data']['data']), total - 2)
        ids1 = [r['id'] for r in first['data']['data']]
        ids2 = [r['id'] for r in second['data']['data']]
        self.assertFalse(set(ids1) & set(ids2), 'user pages must not overlap')

        status, empty = self._json('GET', V2_USER_FETCH_PATH + '?current=99&pageSize=10',
                                   token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(empty['data']['data'], [])
        self.assertEqual(empty['data']['total'], total)

    def test_v2_user_fetch_search_is_email_substring_case_insensitive(self):
        status, hit = self._json('GET', V2_USER_FETCH_PATH + '?search=bob',
                                 token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(hit['data']['total'], 1)
        self.assertEqual(len(hit['data']['data']), 1)
        self.assertTrue('bob' in hit['data']['data'][0]['email'].lower(),
                        'search must match the requested email substring')

        status, upper = self._json('GET', V2_USER_FETCH_PATH + '?search=BOB',
                                   token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(upper['data']['total'], 1)

        status, miss = self._json('GET', V2_USER_FETCH_PATH + '?search=nobody-here',
                                  token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(miss['data']['total'], 0)
        self.assertEqual(miss['data']['data'], [])

    def test_v2_user_fetch_missing_or_bad_token_is_401(self):
        status, payload = self._json('GET', V2_USER_FETCH_PATH)
        self.assertEqual(status, 401)
        self.assertEqual(payload, {'error': 'unauthorized'})
        for token in (fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN, 'not-a-fixture-token'):
            with self.subTest(token=token):
                status, payload = self._json('GET', V2_USER_FETCH_PATH, token=token)
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_user_fetch_unavailable_switch_returns_503(self):
        status, payload = self._json('GET', V2_USER_FETCH_PATH + '?unavailable=1',
                                     token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 503)
        self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_user_set_invite_owner_success_is_fixed_true(self):
        body = json.dumps({'id': 1001, 'invite_user_id': 1002,
                           'secret': 'set-invite-body-marker'}).encode()
        status, payload = self._json('POST', V2_USER_SET_INVITE_PATH,
                                     token=fixture.OWNER_TOKEN, body=body)
        self.assertEqual(status, 200)
        self.assertEqual(payload, {
            'status': 'success',
            'message': '操作成功',
            'data': True,
            'error': None,
        })

        # The result is fixed and independent of a different request body.
        status, again = self._json(
            'POST', V2_USER_SET_INVITE_PATH + '?query-marker=not-in-response',
            token=fixture.OWNER_TOKEN,
            body=json.dumps({'id': 1003, 'invite_user_id': None,
                             'secret': 'another-set-invite-marker'}).encode())
        self.assertEqual(status, 200)
        self.assertEqual(again, payload)

    def test_v2_user_set_invite_missing_or_bad_token_is_401(self):
        for token in (None, fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                      'not-a-fixture-token'):
            with self.subTest(token=token):
                status, payload = self._json(
                    'POST', V2_USER_SET_INVITE_PATH,
                    token=token, body=b'{"id":1001}')
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_user_set_invite_unavailable_switch_returns_503(self):
        status, payload = self._json(
            'POST', V2_USER_SET_INVITE_PATH + '?unavailable=1',
            token=fixture.OWNER_TOKEN, body=b'{"id":1001}')
        self.assertEqual(status, 503)
        self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_user_history_fixed_pagination_and_selector_queries(self):
        expected = {
            'status': 'success',
            'message': '操作成功',
            'data': {
                'data': [],
                'total': 0,
                'current': 2,
                'pageSize': 7,
            },
            'error': None,
        }
        for selector in ('user_id=1001', 'id=1001'):
            with self.subTest(selector=selector):
                status, payload = self._json(
                    'GET', V2_USER_HISTORY_PATH + '?' + selector +
                    '&current=2&pageSize=7', token=fixture.OWNER_TOKEN)
                self.assertEqual(status, 200)
                self.assertEqual(payload, expected)

        status, defaults = self._json('GET', V2_USER_HISTORY_PATH + '?id=1001',
                                      token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 200)
        self.assertEqual(defaults, {
            'status': 'success',
            'message': '操作成功',
            'data': {'data': [], 'total': 0, 'current': 1, 'pageSize': 20},
            'error': None,
        })

    def test_v2_user_history_missing_or_bad_token_is_401(self):
        for token in (None, fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                      'not-a-fixture-token'):
            with self.subTest(token=token):
                status, payload = self._json(
                    'GET', V2_USER_HISTORY_PATH + '?user_id=1001', token=token)
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_user_history_unavailable_switch_returns_503(self):
        status, payload = self._json(
            'GET', V2_USER_HISTORY_PATH + '?id=1001&unavailable=1',
            token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 503)
        self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_user_history_and_set_invite_never_echo_body_or_query(self):
        body_marker = 'set-invite-body-secret-marker'
        query_marker = 'history-query-secret-marker'
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            status, invite = self._json(
                'POST', V2_USER_SET_INVITE_PATH + '?query=' + query_marker,
                token=fixture.OWNER_TOKEN,
                body=json.dumps({'id': 1001, 'invite_user_id': body_marker}).encode())
            self.assertEqual(status, 200)
            status, history = self._json(
                'GET', V2_USER_HISTORY_PATH +
                '?user_id=' + query_marker + '&current=3&pageSize=4',
                token=fixture.OWNER_TOKEN)
            self.assertEqual(status, 200)

        for payload in (invite, history):
            serialized = json.dumps(payload, ensure_ascii=False)
            self.assertNotIn(body_marker, serialized)
            self.assertNotIn(query_marker, serialized)
        log = buffer.getvalue()
        for marker in (body_marker, query_marker, fixture.OWNER_TOKEN,
                       'Bearer', 'Authorization'):
            self.assertNotIn(marker, log)
        self.assertIn('POST /api/v2/fixture/user/setInviteUser', log)
        self.assertIn('GET /api/v2/fixture/user/history', log)

    def test_v2_user_actions_owner_success(self):
        for path in (V2_USER_ACTION_PATHS[0], V2_USER_ACTION_PATHS[1]):
            with self.subTest(path=path):
                status, payload = self._json(
                    'POST', path, token=fixture.OWNER_TOKEN,
                    body=json.dumps({'scope': 'selected',
                                     'user_ids': ['11111111-1111-4111-8111-111111111111']}).encode())
                self.assertEqual(status, 200)
                self.assertEqual(payload.get('status'), 'success')
                self.assertEqual(payload.get('error'), None)
                self._int(payload['data'].get('updated'), 'action.updated')
                self._str(payload['data'].get('scope'), 'action.scope')

        status, payload = self._json(
            'POST', V2_USER_ACTION_PATHS[2], token=fixture.OWNER_TOKEN,
            body=json.dumps({'id': 1001}).encode())
        self.assertEqual(status, 200)
        self.assertEqual(payload.get('status'), 'success')
        self.assertEqual(payload['data'].get('id'), fixture.FIXTURE_USER_NATIVE_ID)
        self.assertEqual(payload['data'].get('uuid'), fixture.FIXTURE_RESET_SECRET_UUID)
        self._str(payload['data'].get('uuid'), 'resetSecret.uuid')

    def test_v2_user_actions_missing_or_bad_token_is_401(self):
        for path in V2_USER_ACTION_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('POST', path, body=b'{}')
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})
                status, payload = self._json('POST', path, token=fixture.NON_OWNER_TOKEN, body=b'{}')
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_user_actions_unavailable_switch_returns_503(self):
        for path in V2_USER_ACTION_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('POST', path + '?unavailable=1',
                                             token=fixture.OWNER_TOKEN, body=b'{}')
                self.assertEqual(status, 503)
                self.assertEqual(payload, {'error': 'database_unavailable'})

    # ---- XBoard v2 admin user save / update ------------------------------

    def test_v2_user_save_and_update_owner_success(self):
        status, saved = self._json(
            'POST', V2_USER_WRITE_PATHS[0], token=fixture.OWNER_TOKEN,
            body=json.dumps({'email': 'new@example.test',
                             'password': 'fixture-pass-placeholder',
                             'plan_id': 1}).encode())
        self.assertEqual(status, 200)
        self.assertEqual(saved.get('status'), 'success')
        self.assertEqual(saved.get('message'), '操作成功')
        self.assertEqual(saved.get('error'), None)
        data = saved.get('data')
        self.assertTrue(isinstance(data, dict), 'save data must be an object')
        self._int(data.get('id'), 'save.id')
        self.assertEqual(data['id'], fixture.FIXTURE_USER_COMPAT_ID)
        self._str(data.get('native_id'), 'save.native_id')
        self.assertEqual(data['native_id'], fixture.FIXTURE_USER_NATIVE_ID)
        self._int(data.get('updated'), 'save.updated')
        self.assertEqual(data['updated'], 1)

        # A different body must yield the identical fixed envelope: the request
        # body is neither persisted nor reflected back.
        status, saved_again = self._json(
            'POST', V2_USER_WRITE_PATHS[0], token=fixture.OWNER_TOKEN,
            body=json.dumps({'email': 'other@example.test',
                             'password': 'another-fixture-placeholder'}).encode())
        self.assertEqual(status, 200)
        self.assertEqual(saved_again.get('data'), data,
                         'save response must be fixed, independent of the request body')

        status, updated = self._json(
            'POST', V2_USER_WRITE_PATHS[1], token=fixture.OWNER_TOKEN,
            body=json.dumps({'id': 1001, 'remarks': 'fixture update'}).encode())
        self.assertEqual(status, 200)
        self.assertEqual(updated.get('status'), 'success')
        self.assertEqual(updated.get('error'), None)
        self.assertTrue(updated.get('data') is True,
                        'update data must be the boolean true')

    def test_v2_user_save_and_update_missing_or_bad_token_is_401(self):
        for path in V2_USER_WRITE_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('POST', path, body=b'{}')
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})
                for token in (fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                              'not-a-fixture-token'):
                    with self.subTest(path=path, token=token):
                        status, payload = self._json('POST', path, token=token, body=b'{}')
                        self.assertEqual(status, 401)
                        self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_user_save_and_update_unavailable_switch_returns_503(self):
        for path in V2_USER_WRITE_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('POST', path + '?unavailable=1',
                                             token=fixture.OWNER_TOKEN, body=b'{}')
                self.assertEqual(status, 503)
                self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_user_save_and_update_body_drained_never_logged_or_echoed(self):
        password_marker = 'save-password-marker-do-not-log'
        body_marker = 'update-body-marker-do-not-log'
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            status, saved = self._json(
                'POST', V2_USER_WRITE_PATHS[0], token=fixture.OWNER_TOKEN,
                body=json.dumps({'email': 'new@example.test',
                                 'password': password_marker}).encode())
            self.assertEqual(status, 200)
            status, updated = self._json(
                'POST', V2_USER_WRITE_PATHS[1], token=fixture.OWNER_TOKEN,
                body=json.dumps({'id': 1001, 'remarks': body_marker}).encode())
            self.assertEqual(status, 200)
        # The fixed envelopes must not echo any part of the request body.
        for label, payload in (('save', saved), ('update', updated)):
            serialized = json.dumps(payload)
            self.assertFalse(password_marker in serialized,
                             '%s response echoed the password body' % label)
            self.assertFalse(body_marker in serialized,
                             '%s response echoed the request body' % label)
        log = buffer.getvalue()
        for label, needle in (
            ('owner-token', fixture.OWNER_TOKEN),
            ('authorization-scheme', 'Bearer'),
            ('authorization-header', 'Authorization'),
            ('save-password-body', password_marker),
            ('update-body', body_marker),
        ):
            self.assertFalse(needle in log, 'fixture log leaked %s' % label)
        # Method + path are logged; bodies and the query string are not.
        self.assertTrue('/api/v2/fixture/user/save' in log, 'expected a method+path log line')
        self.assertTrue('/api/v2/fixture/user/update' in log, 'expected a method+path log line')

    def test_v2_user_action_body_and_secret_never_logged(self):
        marker = 'action-body-marker-value'
        search_marker = 'log-search-marker'
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            self._request('POST', V2_USER_ACTION_PATHS[0], token=fixture.OWNER_TOKEN,
                          body=json.dumps({'scope': 'selected', 'user_ids': [marker]}).encode())
            self._request('POST', V2_USER_ACTION_PATHS[2], token=fixture.OWNER_TOKEN,
                          body=json.dumps({'id': marker}).encode())
            self._request('GET', V2_USER_FETCH_PATH + '?search=' + search_marker,
                          token=fixture.OWNER_TOKEN)
        log = buffer.getvalue()
        for label, needle in (
            ('owner-token', fixture.OWNER_TOKEN),
            ('authorization-scheme', 'Bearer'),
            ('authorization-header', 'Authorization'),
            ('action-body', marker),
            ('query-search', search_marker),
            ('reset-secret-uuid', fixture.FIXTURE_RESET_SECRET_UUID),
        ):
            self.assertFalse(needle in log, 'fixture log leaked %s' % label)
        # Method + path are logged; bodies, the query string and secrets are not.
        self.assertTrue('/api/v2/fixture/user/ban' in log, 'expected a method+path log line')
        self.assertTrue('/api/v2/fixture/user/resetSecret' in log,
                        'expected a method+path log line')

    # ---- XBoard v2 admin user batch update / delete ----------------------

    def test_v2_user_batch_owner_success_is_selected_scope_passport(self):
        for path in V2_USER_BATCH_PATHS:
            with self.subTest(path=path):
                status, payload = self._json(
                    'POST', path, token=fixture.OWNER_TOKEN,
                    body=json.dumps({'scope': 'selected',
                                     'user_ids': [1001, 1002]}).encode())
                self.assertEqual(status, 200)
                self.assertEqual(payload.get('status'), 'success')
                self.assertEqual(payload.get('message'), '操作成功')
                self.assertEqual(payload.get('error'), None)
                data = payload.get('data')
                self.assertTrue(isinstance(data, dict), 'batch data must be an object')
                self._int(data.get('updated'), 'batch.updated')
                self.assertTrue(data['updated'] >= 1, 'batch.updated must be positive')
                self._str(data.get('scope'), 'batch.scope')
                self.assertEqual(data['scope'], 'selected')

    def test_v2_user_batch_response_is_independent_of_body(self):
        # A different body (other ids / scope / extra fields / empty) must yield
        # the identical fixed envelope: the request is neither persisted nor
        # reflected back.
        bodies = (
            {'scope': 'selected', 'user_ids': [1001]},
            {'scope': 'selected', 'user_ids': [1001, 1002, 1003],
             'remarks': 'batch changed', 'discount': 17},
            {'scope': 'all', 'filter': {'status': 0}},
            {},
        )
        for path in V2_USER_BATCH_PATHS:
            with self.subTest(path=path):
                baseline = None
                for body in bodies:
                    status, payload = self._json(
                        'POST', path, token=fixture.OWNER_TOKEN,
                        body=json.dumps(body).encode())
                    self.assertEqual(status, 200)
                    if baseline is None:
                        baseline = payload
                    else:
                        self.assertEqual(
                            payload, baseline,
                            'batch response must be fixed, independent of the request body')
                self.assertEqual(baseline['data']['scope'], 'selected')
                self.assertEqual(baseline['data']['updated'], 1)

    def test_v2_user_batch_missing_or_bad_token_is_401(self):
        for path in V2_USER_BATCH_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('POST', path, body=b'{}')
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})
                for token in (fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                              'not-a-fixture-token'):
                    with self.subTest(path=path, token=token):
                        status, payload = self._json('POST', path, token=token, body=b'{}')
                        self.assertEqual(status, 401)
                        self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_user_batch_unavailable_switch_returns_503(self):
        for path in V2_USER_BATCH_PATHS:
            with self.subTest(path=path):
                status, payload = self._json('POST', path + '?unavailable=1',
                                             token=fixture.OWNER_TOKEN, body=b'{}')
                self.assertEqual(status, 503)
                self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_user_batch_body_drained_never_logged_or_echoed(self):
        marker = 'batch-body-marker-do-not-log'
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            for path in V2_USER_BATCH_PATHS:
                status, payload = self._json(
                    'POST', path, token=fixture.OWNER_TOKEN,
                    body=json.dumps({'scope': 'selected', 'user_ids': [marker],
                                     'remarks': marker}).encode())
                self.assertEqual(status, 200)
                serialized = json.dumps(payload)
                self.assertFalse(marker in serialized,
                                 'batch response echoed the request body')
        log = buffer.getvalue()
        for label, needle in (
            ('owner-token', fixture.OWNER_TOKEN),
            ('authorization-scheme', 'Bearer'),
            ('authorization-header', 'Authorization'),
            ('batch-body', marker),
        ):
            self.assertFalse(needle in log, 'fixture log leaked %s' % label)
        # Method + path are logged; the body and the query string are not.
        self.assertTrue('/api/v2/fixture/user/batchUpdate' in log,
                        'expected a method+path log line')
        self.assertTrue('/api/v2/fixture/user/batchDelete' in log,
                        'expected a method+path log line')

    # ---- XBoard v2 admin user selected CSV export (dumpCSV) --------------

    def test_v2_user_dump_csv_owner_success_raw_export(self):
        body = json.dumps({'scope': 'selected', 'user_ids': [1001]}).encode()
        status, headers, raw = self._raw('POST', V2_USER_DUMP_CSV_PATH,
                                         token=fixture.OWNER_TOKEN, body=body)
        self.assertEqual(status, 200)
        self.assertTrue(raw.startswith(b'\xef\xbb\xbf'),
                        'CSV export must start with a UTF-8 BOM')
        ctype = headers.get('Content-Type', '')
        self.assertTrue(ctype.startswith('text/csv'), 'Content-Type must be text/csv')
        self.assertTrue('charset=utf-8' in ctype.lower(), 'CSV must declare a utf-8 charset')
        self.assertEqual(headers.get('Content-Disposition'),
                         'attachment; filename=users.csv')

        text = raw.decode('utf-8-sig')
        self.assertTrue(text.startswith(fixture.CSV_HEADER + '\r\n'),
                        'CSV must open with the exact header row')
        self.assertTrue(text.endswith('\r\n'), 'CSV rows must end with CRLF')

        rows = list(csv.reader(io.StringIO(text)))
        self.assertEqual(rows[0], list(fixture.CSV_COLUMNS))
        self.assertEqual(len(rows), len(fixture.CSV_ROWS) + 1)

        # A different body yields the identical export: the body is drained, not
        # persisted, and cannot influence the download.
        status2, _, raw2 = self._raw('POST', V2_USER_DUMP_CSV_PATH,
                                     token=fixture.OWNER_TOKEN,
                                     body=json.dumps({'scope': 'all'}).encode())
        self.assertEqual(status2, 200)
        self.assertEqual(raw2, raw,
                         'dumpCSV export must be fixed, independent of the request body')

    def test_v2_user_dump_csv_formula_injection_is_neutralized(self):
        status, _, raw = self._raw('POST', V2_USER_DUMP_CSV_PATH,
                                   token=fixture.OWNER_TOKEN, body=b'{}')
        self.assertEqual(status, 200)
        text = raw.decode('utf-8-sig')
        rows = list(csv.reader(io.StringIO(text)))
        # No exported cell may begin with a raw spreadsheet formula character;
        # the fixture prefixes such cells with a single quote.
        for row in rows[1:]:
            for cell in row:
                self.assertFalse(cell[:1] in ('=', '+', '-', '@'),
                                 'CSV cell must not start a formula: %r' % cell)
        # The raw bytes must never open a cell with a formula character (after a
        # field separator or an opening quote).
        self.assertFalse('"=' in text, 'raw CSV must not open a cell with "="')
        flat = [cell for row in rows for cell in row]
        self.assertTrue(any(cell.startswith("'=") for cell in flat),
                        'the =HYPERLINK probe must be quote-prefixed')
        self.assertTrue(any(cell == "' =1+1" for cell in flat),
                        'a formula after leading whitespace must be quote-prefixed')

    def test_v2_user_dump_csv_missing_or_bad_token_is_401(self):
        status, payload = self._json('POST', V2_USER_DUMP_CSV_PATH, body=b'{}')
        self.assertEqual(status, 401)
        self.assertEqual(payload, {'error': 'unauthorized'})
        for token in (fixture.EXPIRED_TOKEN, fixture.NON_OWNER_TOKEN,
                      'not-a-fixture-token'):
            with self.subTest(token=token):
                status, payload = self._json('POST', V2_USER_DUMP_CSV_PATH,
                                             token=token, body=b'{}')
                self.assertEqual(status, 401)
                self.assertEqual(payload, {'error': 'unauthorized'})

    def test_v2_user_dump_csv_unavailable_switch_returns_503(self):
        status, payload = self._json('POST', V2_USER_DUMP_CSV_PATH + '?unavailable=1',
                                     token=fixture.OWNER_TOKEN, body=b'{}')
        self.assertEqual(status, 503)
        self.assertEqual(payload, {'error': 'database_unavailable'})

    def test_v2_user_dump_csv_body_and_query_never_logged_or_echoed(self):
        body_marker = 'dump-csv-body-marker-do-not-log'
        query_marker = 'dump-csv-query-marker'
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            status, _, raw = self._raw(
                'POST', V2_USER_DUMP_CSV_PATH + '?search=' + query_marker,
                token=fixture.OWNER_TOKEN,
                body=json.dumps({'scope': 'selected', 'user_ids': [body_marker]}).encode())
            self.assertEqual(status, 200)
        text = raw.decode('utf-8-sig', 'replace')
        self.assertFalse(body_marker in text, 'dumpCSV response echoed the request body')
        self.assertFalse(query_marker in text, 'dumpCSV response echoed the query string')
        log = buffer.getvalue()
        for label, needle in (
            ('owner-token', fixture.OWNER_TOKEN),
            ('authorization-scheme', 'Bearer'),
            ('authorization-header', 'Authorization'),
            ('dump-csv-body', body_marker),
            ('query-search', query_marker),
        ):
            self.assertFalse(needle in log, 'fixture log leaked %s' % label)
        # Method + path are logged; the body and the query string are not.
        self.assertTrue('/api/v2/fixture/user/dumpCSV' in log,
                        'expected a method+path log line')

    # ---- bounded routing --------------------------------------------------

    def test_unknown_path_and_wrong_method_are_bounded(self):
        status, payload = self._json('GET', '/api/v1/admin/does-not-exist', token=fixture.OWNER_TOKEN)
        self.assertEqual(status, 404)
        self.assertEqual(payload, {'error': 'not_found'})

        status, payload = self._json('POST', '/api/v1/admin/summary',
                                     token=fixture.OWNER_TOKEN, body=b'{}')
        self.assertEqual(status, 405)
        self.assertEqual(payload, {'error': 'method_not_allowed'})

        status, payload = self._json('GET', '/api/v1/admin/login')
        self.assertEqual(status, 405)
        self.assertEqual(payload, {'error': 'method_not_allowed'})

    # ---- secret hygiene ---------------------------------------------------

    def test_fixture_log_never_contains_tokens_or_bodies(self):
        buffer = io.StringIO()
        with redirect_stderr(buffer):
            self._request('GET', '/api/v1/admin/me', token=fixture.OWNER_TOKEN)
            self._request('POST', '/api/v1/admin/login',
                          body=b'{"email":"admin@example.test","password":"ignored-placeholder"}')
            self._request('GET', '/api/v1/admin/audit?cursor=42', token=fixture.OWNER_TOKEN)
        log = buffer.getvalue()
        for label, needle in (
            ('owner-token', fixture.OWNER_TOKEN),
            ('non-owner-token', fixture.NON_OWNER_TOKEN),
            ('expired-token', fixture.EXPIRED_TOKEN),
            ('authorization-scheme', 'Bearer'),
            ('authorization-header', 'Authorization'),
            ('password-field', 'password'),
            ('request-body', 'ignored-placeholder'),
        ):
            self.assertFalse(needle in log, 'fixture log leaked %s' % label)
        # Method + path are logged; the query string must not be.
        self.assertTrue('/api/v1/admin/me' in log, 'expected a method+path log line')


if __name__ == '__main__':
    unittest.main(verbosity=2)
