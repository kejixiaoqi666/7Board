"""Local regression tests for the dashboard acceptance fixture."""
import http.client
import io
import json
import subprocess
import threading
import unittest
import uuid
from contextlib import redirect_stderr

import ui_account_fixture as account
import ui_dashboard_fixture as dashboard
import ui_matrix_server as matrix


class DashboardTests(unittest.TestCase):
    def _start(self, side, scenario='active', color_scheme=None):
        if side == 'reference':
            server = dashboard.ThreadingHTTPServer(('127.0.0.1', 0),
                                                dashboard.DashboardReferenceHandler)
        else:
            server = account.FixtureServer(('127.0.0.1', 0))
            server.RequestHandlerClass = dashboard.DashboardCandidateHandler
        server.scenario = scenario
        server.color_scheme = color_scheme
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        return server, thread

    def _request(self, server, method, path, body=None):
        conn = http.client.HTTPConnection('127.0.0.1', server.server_port, timeout=3)
        try:
            conn.request(method, path, body=body)
            resp = conn.getresponse()
            return resp.status, resp.read()
        finally:
            conn.close()

    def _stop(self, server, thread):
        try:
            self._request(server, 'POST', '/__fixture_stop')
            thread.join(2)
        finally:
            if thread.is_alive():
                server.shutdown()
                thread.join(2)
            server.server_close()

    def test_reference_index_injects_session_and_locale_only_in_html(self):
        server, thread = self._start('reference')
        try:
            status, html = self._request(server, 'GET', '/')
            self.assertEqual(status, 200)
            self.assertIn(b'<script>\n', html)
            self.assertIn(b'VUE_NAIVE_ACCESS_TOKEN', html)
            self.assertIn(b'VUE_NAIVE_LOCALE', html)
            self.assertIn(b'JSON.stringify', html)
            self.assertIn(b"value: 'Bearer fixture-dashboard-session'", html)
            self.assertIn(b"value: 'zh-CN'", html)
            # Injection is confined to HTML responses only.
            status, env = self._request(server, 'GET', '/env.js')
            self.assertEqual(status, 200)
            self.assertNotIn(b'VUE_NAIVE_ACCESS_TOKEN', env)
            status, cfg = self._request(server, 'GET', '/api/v1/guest/comm/config')
            self.assertEqual(status, 200)
            self.assertNotIn(b'VUE_NAIVE_ACCESS_TOKEN', cfg)
            self.assertNotIn(b'Bearer fixture-dashboard-session', cfg)
        finally:
            self._stop(server, thread)

    def test_active_whitelist_shapes_on_both_sides(self):
        for side in ('reference', 'candidate'):
            with self.subTest(side=side):
                server, thread = self._start(side, scenario='active')
                try:
                    status, body = self._request(server, 'GET', '/api/v1/user/getSubscribe')
                    payload = json.loads(body)
                    if side == 'reference':
                        self.assertEqual(status, 200)
                        self.assertEqual(payload['code'], 0)
                        data = payload['data']
                    else:
                        self.assertEqual(status, 200)
                        self.assertEqual(payload['status'], 'success')
                        self.assertIsNone(payload['error'])
                        data = payload['data']
                    self.assertEqual(data['plan_id'], 1)
                    self.assertEqual(data['plan'], {'name': '标准订阅'})
                    self.assertEqual(data['u'], dashboard.U_1GIB)
                    self.assertEqual(data['d'], dashboard.D_4GIB)
                    self.assertEqual(data['transfer_enable'], dashboard.T_100GIB)
                    self.assertIsNone(data['expired_at'])
                    self.assertIsNone(data['next_reset_at'])
                    self.assertEqual(data['email'], dashboard.USER_EMAIL)
                    uuid.UUID(data['uuid'])  # must be a valid uuid
                    self.assertEqual(data['token'], dashboard.SUB_TOKEN)

                    _, body = self._request(server, 'GET', '/api/v1/user/getStat')
                    stat = json.loads(body)
                    self.assertEqual(stat['data' if side == 'candidate' else 'data'], [0, 0, 0])
                    if side == 'reference':
                        self.assertEqual(stat['code'], 0)
                    else:
                        self.assertEqual(stat['status'], 'success')

                    _, body = self._request(server, 'GET', '/api/v1/user/server/fetch')
                    nodes = json.loads(body)['data']
                    self.assertEqual(len(nodes), 2)
                    self.assertEqual(nodes[0]['name'], 'fixture-node-a')

                    _, body = self._request(server, 'GET', '/api/v1/user/order/fetch')
                    self.assertEqual(json.loads(body)['data'], [])

                    # notice is bare JSON on both sides.
                    status, body = self._request(server, 'GET', '/api/v1/user/notice/fetch')
                    notice = json.loads(body)
                    self.assertEqual(status, 200)
                    self.assertEqual(notice, {'data': [], 'total': 0})

                    _, body = self._request(server, 'GET', '/api/v1/user/info')
                    info = json.loads(body)['data']
                    for key in ('email', 'transfer_enable', 'last_login_at', 'created_at',
                                'banned', 'remind_expire', 'remind_traffic', 'expired_at',
                                'balance', 'commission_balance', 'plan_id', 'discount',
                                'commission_rate', 'telegram_id', 'uuid', 'avatar_url'):
                        self.assertIn(key, info, key)

                    _, body = self._request(server, 'GET', '/api/v1/auth/me')
                    me = json.loads(body)  # bare
                    self.assertEqual(me['email'], dashboard.USER_EMAIL)
                    self.assertEqual(me['traffic_limit_bytes'], dashboard.T_100GIB)

                    _, body = self._request(server, 'GET', '/api/v1/user/subscription/link')
                    link = json.loads(body)  # bare
                    self.assertEqual(link['subscription_url'],
                                     dashboard.SUBSCRIBE_URL)

                    _, body = self._request(server, 'GET', '/api/v1/user/comm/config')
                    cfg = json.loads(body)['data']
                    self.assertEqual(cfg['currency'], 'CNY')
                    self.assertEqual(cfg['currency_symbol'], '¥')
                    self.assertEqual(cfg['withdraw_close'], 1)
                finally:
                    self._stop(server, thread)

    def test_empty_scenario_null_plan(self):
        for side in ('reference', 'candidate'):
            with self.subTest(side=side):
                server, thread = self._start(side, scenario='empty')
                try:
                    _, body = self._request(server, 'GET', '/api/v1/user/getSubscribe')
                    sub = json.loads(body)['data']
                    self.assertIsNone(sub['plan_id'])
                    self.assertIsNone(sub['plan'])
                    self.assertEqual(sub['u'], 0)
                    self.assertEqual(sub['transfer_enable'], 0)
                    _, body = self._request(server, 'GET', '/api/v1/user/info')
                    self.assertIsNone(json.loads(body)['data']['plan_id'])
                    self.assertIsNone(json.loads(body)['data']['uuid'])
                finally:
                    self._stop(server, thread)

    def test_unauthorized_post_405_and_logout_revokes(self):
        for side in ('reference', 'candidate'):
            with self.subTest(side=side):
                server, thread = self._start(side)
                try:
                    # Business POSTs other than /auth/logout are 405 (no bodies
                    # are read, logged, stored or forwarded).
                    self.assertEqual(self._request(server, 'POST', '/api/v1/user/info', b'{}')[0], 405)
                    self.assertEqual(self._request(server, 'POST', '/api/v1/auth/logout', b'')[0], 200)
                    status, body = self._request(server, 'POST', '/api/v1/auth/logout', b'')
                    self.assertEqual(json.loads(body), {'revoked': True})
                finally:
                    self._stop(server, thread)

    def test_loopback_bind_and_unknown_api_never_success(self):
        for side in ('reference', 'candidate'):
            with self.subTest(side=side):
                server, thread = self._start(side)
                try:
                    self.assertEqual(server.server_address[0], '127.0.0.1')
                    # Unknown API paths retain each inherited fixture's rejection.
                    status, body = self._request(server, 'GET', '/api/v1/user/does-not-exist')
                    self.assertEqual(status, 401 if side == 'reference' else 404)
                    self.assertNotIn(b'"code": 0', body)
                    self.assertNotIn(b'"status": "success"', body)
                    # Subscription endpoint requires the exact fictional token.
                    self.assertEqual(self._request(server, 'GET', '/api/v1/client/subscribe')[0], 404)
                    status, body = self._request(server, 'GET',
                                                 dashboard.SUBSCRIBE_URL)
                    self.assertEqual(status, 200)
                    self.assertIn(b'fixture subscription placeholder', body)
                finally:
                    self._stop(server, thread)

    def test_live_candidate_payloads_pass_the_real_sdk(self):
        runner = r"""
import { createAccountApi } from './frontends/packages/api/src/index.ts';
const baseUrl = process.argv[1];
const api = createAccountApi({ baseUrl, getAuthData: () => 'Bearer fixture-dashboard-session' });
const subscription = await api.getDashboardSubscription();
await api.getDashboardStat();
await api.getNotices();
await api.getServers();
if (subscription.plan_id !== (process.argv[2] === 'active' ? 1 : null)) throw new Error('scenario mismatch');
"""
        for scenario in ('active', 'empty'):
            with self.subTest(scenario=scenario):
                server, thread = self._start('candidate', scenario=scenario)
                try:
                    result = subprocess.run(
                        ['node', '--experimental-strip-types', '--input-type=module', '-e', runner,
                         f'http://127.0.0.1:{server.server_port}/api/v1', scenario],
                        cwd=dashboard.PROJECT_ROOT, capture_output=True, timeout=15)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                finally:
                    self._stop(server, thread)

    def test_no_sensitive_material_in_logs_or_business_responses(self):
        for side in ('reference', 'candidate'):
            with self.subTest(side=side):
                server, thread = self._start(side)
                buffer = io.StringIO()
                try:
                    with redirect_stderr(buffer):
                        self._request(server, 'GET', '/api/v1/user/getSubscribe')
                        self._request(server, 'GET', dashboard.SUBSCRIBE_URL)
                    log = buffer.getvalue()
                    # The candidate side logs method+path only; the reference
                    # side logs nothing. Either way: no secrets, no query
                    # strings, no bodies.
                    for secret in ('fixture-dashboard-session', 'fixture-subscription',
                                   'Bearer', 'token=', '{}'):
                        self.assertNotIn(secret, log, secret)
                    # The session value only ever appears in injected HTML, and
                    # the business responses never carry it.
                    for path in ('/api/v1/user/info', '/api/v1/auth/me'):
                        _, body = self._request(server, 'GET', path)
                        self.assertNotIn(b'Bearer fixture-dashboard-session', body)
                finally:
                    self._stop(server, thread)


if __name__ == '__main__':
    unittest.main(verbosity=2)
