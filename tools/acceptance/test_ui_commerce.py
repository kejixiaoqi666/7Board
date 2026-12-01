"""Local regression tests for the commerce acceptance fixture."""
import http.client
import io
import json
import threading
import unittest
from contextlib import redirect_stderr

import ui_commerce_fixture as commerce


class CommerceTests(unittest.TestCase):
    def _start(self, scenario='pending'):
        server = commerce.build_server(0, scenario)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        return server, thread

    def _request(self, server, method, path, body=None, headers=None):
        conn = http.client.HTTPConnection('127.0.0.1', server.server_port, timeout=3)
        try:
            conn.request(method, path, body=body, headers=dict(headers or {}))
            resp = conn.getresponse()
            return resp.status, resp.read()
        finally:
            conn.close()

    def _auth(self):
        return {'Authorization': commerce.AUTH_VALUE}

    def _json_post(self, server, path, payload, headers=None, as_json=True):
        body = payload if as_json is False else (
            payload if isinstance(payload, bytes) else json.dumps(payload).encode('utf-8'))
        hdrs = {'Content-Type': 'application/json'}
        hdrs.update(headers or {})
        return self._request(server, 'POST', path, body=body, headers=hdrs)

    def _stop(self, server, thread):
        try:
            self._request(server, 'POST', '/__fixture_stop')
            thread.join(2)
        finally:
            if thread.is_alive():
                server.shutdown()
                thread.join(2)
            server.server_close()

    def _assert_success(self, status, body):
        self.assertEqual(status, 200)
        payload = json.loads(body)
        self.assertEqual(payload['status'], 'success')
        self.assertEqual(payload['message'], 'Success')
        self.assertIsNone(payload['error'])
        return payload['data']

    def _assert_fail(self, status, body, expected_status, message):
        self.assertEqual(status, expected_status)
        payload = json.loads(body)
        self.assertEqual(payload['status'], 'fail')
        self.assertEqual(payload['message'], message)
        self.assertIsNone(payload['data'])
        self.assertIsNone(payload['error'])

    def test_loopback_bind_and_auth_gating(self):
        server, thread = self._start()
        try:
            self.assertEqual(server.server_address[0], '127.0.0.1')
            self.assertNotEqual(server.server_port, 0)
            # Absent Authorization -> 401 (bare error, never a success envelope).
            status, body = self._request(server, 'GET', '/api/v1/user/plan/fetch')
            self.assertEqual(status, 401)
            self.assertEqual(json.loads(body), {'error': 'missing bearer token'})
            # Any other value, including a plausible-looking one, is rejected.
            for wrong in ('Bearer wrong-value', 'fixture-commerce-session',
                          'Basic Y2xpZW50OnNlY3JldA=='):
                status, body = self._request(
                    server, 'GET', '/api/v1/user/plan/fetch',
                    headers={'Authorization': wrong})
                self.assertEqual(status, 401)
                self.assertEqual(json.loads(body),
                                 {'error': 'invalid or expired session'}, wrong)
            # The exact fixture value is accepted.
            status, body = self._request(server, 'GET', '/api/v1/user/plan/fetch',
                                         headers=self._auth())
            self.assertEqual(status, 200)
            # The auth value is fictional/non-sensitive and never echoed back.
            self.assertNotIn(commerce.AUTH_VALUE.encode('utf-8'), body)
        finally:
            self._stop(server, thread)

    def test_plan_fetch_list_and_id_detail(self):
        server, thread = self._start()
        try:
            status, body = self._request(server, 'GET', '/api/v1/user/plan/fetch',
                                         headers=self._auth())
            plans = self._assert_success(status, body)
            self.assertEqual(len(plans), 1)
            plan = plans[0]
            for key in ('id', 'name', 'tags', 'content', 'capacity_limit',
                        'transfer_enable', 'speed_limit', 'device_limit', 'show',
                        'sell', 'renew', 'reset_traffic_method', 'sort',
                        'created_at', 'updated_at', 'month_price', 'quarter_price',
                        'half_year_price', 'year_price', 'two_year_price',
                        'three_year_price', 'onetime_price', 'reset_price'):
                self.assertIn(key, plan, key)
            self.assertEqual(plan['id'], 1)
            self.assertIs(plan['show'], True)
            self.assertIs(plan['sell'], True)
            self.assertEqual(plan['month_price'], 1000)

            # ?id=1 -> the same single plan object.
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/plan/fetch?id=1',
                                         headers=self._auth())
            single = self._assert_success(status, body)
            self.assertIsInstance(single, dict)
            self.assertEqual(single, plan)

            # Unknown plan id -> fail 404.
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/plan/fetch?id=99',
                                         headers=self._auth())
            self._assert_fail(status, body, 404, 'plan_not_found')

            # Wrong method on a known GET path -> 405.
            status, _ = self._request(server, 'POST', '/api/v1/user/plan/fetch',
                                      body=b'{}')
            self.assertEqual(status, 405)
        finally:
            self._stop(server, thread)

    def test_coupon_check_success_and_errors(self):
        server, thread = self._start()
        try:
            status, body = self._json_post(server, '/api/v1/user/coupon/check',
                                           {'code': commerce.COUPON_CODE,
                                            'plan_id': 1, 'period': 'month_price'},
                                           headers=self._auth())
            coupon = self._assert_success(status, body)
            self.assertEqual(coupon['code'], commerce.COUPON_CODE)
            self.assertEqual(coupon['id'], 1)
            self.assertIn('type', coupon)
            self.assertIn('value', coupon)
            self.assertEqual(coupon['limit_plan_ids'], ['1'])
            self.assertIn('name', coupon)

            # Missing / empty / non-string code -> 422 coupon_empty.
            status, body = self._json_post(server, '/api/v1/user/coupon/check',
                                           {}, headers=self._auth())
            self._assert_fail(status, body, 422, 'coupon_empty')
            status, body = self._json_post(server, '/api/v1/user/coupon/check',
                                           {'code': '   '}, headers=self._auth())
            self._assert_fail(status, body, 422, 'coupon_empty')
            status, body = self._json_post(server, '/api/v1/user/coupon/check',
                                           {'code': 123}, headers=self._auth())
            self._assert_fail(status, body, 422, 'coupon_empty')

            # Unknown code -> 400 coupon_invalid.
            status, body = self._json_post(server, '/api/v1/user/coupon/check',
                                           {'code': 'NOT-A-CODE'}, headers=self._auth())
            self._assert_fail(status, body, 400, 'coupon_invalid')

            # Non-JSON body -> 422.
            status, body = self._json_post(server, '/api/v1/user/coupon/check',
                                           b'not-json', as_json=False,
                                           headers=self._auth())
            self._assert_fail(status, body, 422, 'coupon_empty')
        finally:
            self._stop(server, thread)

    def test_order_save_idempotency_and_validation(self):
        server, thread = self._start()
        try:
            valid = {'plan_id': 1, 'period': 'month_price'}
            key = 'fixture-idem-key-1'

            # First save returns the fixed trade_no.
            status, first = self._json_post(server, '/api/v1/user/order/save',
                                            valid, headers={**self._auth(),
                                                            'idempotency-key': key})
            self.assertEqual(self._assert_success(status, first), commerce.TRADE_NO)

            # Same idempotency-key replays the identical response (same trade_no).
            status, replay = self._json_post(server, '/api/v1/user/order/save',
                                             valid, headers={**self._auth(),
                                                             'idempotency-key': key})
            self.assertEqual(self._assert_success(status, replay), commerce.TRADE_NO)
            self.assertEqual(replay, first)

            # Exactly one order exists regardless of repeated saves.
            status, body = self._request(server, 'GET', '/api/v1/user/order/fetch',
                                         headers=self._auth())
            orders = self._assert_success(status, body)
            self.assertEqual(len(orders), 1)
            self.assertEqual(orders[0]['trade_no'], commerce.TRADE_NO)

            # A different key (even without idempotency-key) still returns the
            # single fixture order's trade_no.
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           valid, headers=self._auth())
            self.assertEqual(self._assert_success(status, body), commerce.TRADE_NO)

            # Missing / wrong fields -> 422.
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'period': 'month_price'},
                                           headers=self._auth())
            self._assert_fail(status, body, 422, 'plan_id_required')
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'plan_id': '1', 'period': 'month_price'},
                                           headers=self._auth())
            self._assert_fail(status, body, 422, 'plan_id_invalid')
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'plan_id': 1}, headers=self._auth())
            self._assert_fail(status, body, 400, 'period_invalid')
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'plan_id': 1, 'period': 'garbage'},
                                           headers=self._auth())
            self._assert_fail(status, body, 422, 'period_not_available')
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           b'[{bad json', as_json=True,
                                           headers=self._auth())
            self._assert_fail(status, body, 422, 'invalid_json_body')

            # Unknown plan / invalid coupon -> fail.
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'plan_id': 99, 'period': 'month'},
                                           headers=self._auth())
            self._assert_fail(status, body, 404, 'plan_not_found')
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {**valid, 'coupon_code': 'BAD'},
                                           headers=self._auth())
            self._assert_fail(status, body, 400, 'coupon_invalid')
        finally:
            self._stop(server, thread)

    def test_order_fetch_detail_cancel_check_lifecycle(self):
        server, thread = self._start()
        try:
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'plan_id': 1, 'period': 'month_price'},
                                           headers=self._auth())
            self.assertEqual(self._assert_success(status, body), commerce.TRADE_NO)

            # check starts at 0 (pending).
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/check?trade_no=%s'
                                         % commerce.TRADE_NO, headers=self._auth())
            self.assertEqual(self._assert_success(status, body), 0)

            # detail returns the single order.
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/detail?trade_no=%s'
                                         % commerce.TRADE_NO, headers=self._auth())
            order = self._assert_success(status, body)
            self.assertEqual(order['trade_no'], commerce.TRADE_NO)
            self.assertEqual(order['status'], 0)
            self.assertIsNone(order['paid_at'])
            self.assertIsNotNone(order['plan'])

            # fetch list with status filter.
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/fetch?status=0',
                                         headers=self._auth())
            self.assertEqual(len(self._assert_success(status, body)), 1)
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/fetch?status=3',
                                         headers=self._auth())
            self.assertEqual(self._assert_success(status, body), [])

            # cancel flips to status 2.
            status, body = self._json_post(server, '/api/v1/user/order/cancel',
                                           {'trade_no': commerce.TRADE_NO},
                                           headers=self._auth())
            self.assertIs(self._assert_success(status, body), True)
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/check?trade_no=%s'
                                         % commerce.TRADE_NO, headers=self._auth())
            self.assertEqual(self._assert_success(status, body), 2)
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/detail?trade_no=%s'
                                         % commerce.TRADE_NO, headers=self._auth())
            self.assertEqual(self._assert_success(status, body)['status'], 2)

            # Cancelling twice fails.
            status, body = self._json_post(server, '/api/v1/user/order/cancel',
                                           {'trade_no': commerce.TRADE_NO},
                                           headers=self._auth())
            self._assert_fail(status, body, 400, 'order_not_pending')

            # Unknown trade_no -> 400; missing trade_no -> 422.
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/check?trade_no=UNKNOWN',
                                         headers=self._auth())
            self._assert_fail(status, body, 400, 'order_not_found')
            status, body = self._json_post(server, '/api/v1/user/order/cancel',
                                           {}, headers=self._auth())
            self._assert_fail(status, body, 422, 'trade_no_required')
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/detail',
                                         headers=self._auth())
            self._assert_fail(status, body, 422, 'trade_no_required')
        finally:
            self._stop(server, thread)

    def test_check_state_controllable(self):
        server, thread = self._start()
        try:
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'plan_id': 1, 'period': 'month'},
                                           headers=self._auth())
            self.assertEqual(self._assert_success(status, body), commerce.TRADE_NO)

            # The fixture can drive the order to any 0..4 state; check follows.
            for wanted in (3, 4, 0):
                status, body = self._json_post(server, '/__fixture_order_status',
                                               {'status': wanted})
                self.assertEqual(status, 200)
                self.assertEqual(json.loads(body), {'ok': True, 'status': wanted})
                status, body = self._request(
                    server, 'GET',
                    '/api/v1/user/order/check?trade_no=%s' % commerce.TRADE_NO,
                    headers=self._auth())
                self.assertEqual(self._assert_success(status, body), wanted)

            # Paid (3) also surfaces on detail (paid_at set, status 3).
            self._json_post(server, '/__fixture_order_status', {'status': 3})
            status, body = self._request(
                server, 'GET',
                '/api/v1/user/order/detail?trade_no=%s' % commerce.TRADE_NO,
                headers=self._auth())
            order = self._assert_success(status, body)
            self.assertEqual(order['status'], 3)
            self.assertIsNotNone(order['paid_at'])

            # Out-of-range control is rejected.
            status, body = self._json_post(server, '/__fixture_order_status',
                                           {'status': 9})
            self._assert_fail(status, body, 422, 'status_invalid')
        finally:
            self._stop(server, thread)

    def test_scenario_initial_order_state(self):
        for scenario, expected in (('pending', 0), ('paid', 3), ('cancelled', 2)):
            with self.subTest(scenario=scenario):
                server, thread = self._start(scenario)
                try:
                    status, body = self._request(
                        server, 'GET',
                        '/api/v1/user/order/check?trade_no=%s' % commerce.TRADE_NO,
                        headers=self._auth())
                    self.assertEqual(self._assert_success(status, body), expected)
                finally:
                    self._stop(server, thread)

    def test_checkout_never_returns_or_opens_url(self):
        server, thread = self._start()
        try:
            status, body = self._json_post(server, '/api/v1/user/order/save',
                                           {'plan_id': 1, 'period': 'month'},
                                           headers=self._auth())
            self.assertEqual(self._assert_success(status, body), commerce.TRADE_NO)

            # checkout returns bare JSON (no envelope), type 0, prompt data.
            status, body = self._json_post(server, '/api/v1/user/order/checkout',
                                           {'trade_no': commerce.TRADE_NO,
                                            'method': 1}, headers=self._auth())
            self.assertEqual(status, 200)
            result = json.loads(body)
            self.assertEqual(set(result), {'type', 'data'})
            self.assertEqual(result['type'], 0)
            self.assertIsInstance(result['data'], str)
            self.assertNotIn('http://', result['data'].lower())
            self.assertNotIn('https://', result['data'].lower())
            self.assertNotIn('://', result['data'])
            self.assertIn(commerce.CHECKOUT_PROMPT, result['data'])
            # The trade_no / auth value are not present in the prompt.
            self.assertNotIn(commerce.TRADE_NO, result['data'])
            self.assertNotIn(commerce.AUTH_VALUE, result['data'])

            # No external URL could have been resolved: the only requests the
            # fixture ever saw are the ones we just made on 127.0.0.1.
            status, body = self._request(server, 'GET', '/__fixture_stats')
            stats = json.loads(body)
            for method, path in stats['requests']:
                self.assertTrue(path.startswith('/'), path)
                self.assertFalse('http' in path.lower(), path)

            # Unknown / missing trade_no errors.
            status, body = self._json_post(server, '/api/v1/user/order/checkout',
                                           {'trade_no': 'UNKNOWN'}, headers=self._auth())
            self._assert_fail(status, body, 400, 'order_not_found')
            status, body = self._json_post(server, '/api/v1/user/order/checkout',
                                           {}, headers=self._auth())
            self._assert_fail(status, body, 422, 'trade_no_required')
            status, body = self._json_post(server, '/api/v1/user/order/checkout',
                                           {'trade_no': commerce.TRADE_NO,
                                            'method': '1'}, headers=self._auth())
            self._assert_fail(status, body, 422, 'method_invalid')
        finally:
            self._stop(server, thread)

    def test_payment_methods_shape(self):
        server, thread = self._start()
        try:
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/getPaymentMethod',
                                         headers=self._auth())
            methods = self._assert_success(status, body)
            self.assertGreaterEqual(len(methods), 1)
            for method in methods:
                for key in ('id', 'name', 'payment', 'icon',
                            'handling_fee_fixed', 'handling_fee_percent'):
                    self.assertIn(key, method, key)
                self.assertNotIn('url', (method['payment'] or '').lower())
        finally:
            self._stop(server, thread)

    def test_logout_revoked_unknown_api_and_method_mismatch(self):
        server, thread = self._start()
        try:
            # Logout works without auth, mirrors the dashboard fixture.
            status, body = self._request(server, 'POST', '/api/v1/auth/logout', b'')
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(body), {'revoked': True})

            # Unknown business API: GET -> 404, POST -> 405.
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/does-not-exist',
                                         headers=self._auth())
            self._assert_fail(status, body, 404, 'not_found')
            status, body = self._request(server, 'POST',
                                         '/api/v1/user/does-not-exist', b'{}',
                                         headers=self._auth())
            self._assert_fail(status, body, 405, 'method_not_allowed')

            # Known business paths with the wrong method -> 405.
            status, _ = self._request(server, 'GET', '/api/v1/user/order/save',
                                      headers=self._auth())
            self.assertEqual(status, 405)
            status, _ = self._request(server, 'GET', '/api/v1/user/coupon/check',
                                      headers=self._auth())
            self.assertEqual(status, 405)
            status, _ = self._request(server, 'POST', '/api/v1/user/order/fetch',
                                      b'{}', headers=self._auth())
            self.assertEqual(status, 405)
            status, _ = self._request(server, 'POST', '/api/v1/user/order/check',
                                      b'{}', headers=self._auth())
            self.assertEqual(status, 405)
            status, _ = self._request(server, 'GET', '/api/v1/auth/logout')
            self.assertEqual(status, 405)

            # Non-API paths are never success.
            status, body = self._request(server, 'GET', '/', headers=self._auth())
            self._assert_fail(status, body, 404, 'not_found')
        finally:
            self._stop(server, thread)

    def test_request_log_method_path_only_and_no_secrets(self):
        server, thread = self._start()
        buffer = io.StringIO()
        try:
            with redirect_stderr(buffer):
                self._request(server, 'GET', '/api/v1/user/plan/fetch?id=1',
                              headers=self._auth())
                self._json_post(server, '/api/v1/user/order/save',
                                {'plan_id': 1, 'period': 'month_price',
                                 'coupon_code': commerce.COUPON_CODE},
                                headers={**self._auth(),
                                         'idempotency-key': 'fixture-idem-secret'})
                self._request(server, 'GET',
                              '/api/v1/user/order/check?trade_no=%s'
                              % commerce.TRADE_NO, headers=self._auth())
                self._json_post(server, '/api/v1/user/order/checkout',
                                {'trade_no': commerce.TRADE_NO}, headers=self._auth())
                status, body = self._request(server, 'GET', '/__fixture_stats')
            self.assertEqual(status, 200)
            stats = json.loads(body)

            # Strictly (method, path) pairs, path-only, no query strings.
            recorded = stats['requests']
            self.assertIn(['GET', '/api/v1/user/plan/fetch'], recorded)
            self.assertIn(['POST', '/api/v1/user/order/save'], recorded)
            self.assertIn(['GET', '/api/v1/user/order/check'], recorded)
            self.assertIn(['POST', '/api/v1/user/order/checkout'], recorded)
            for method, path in recorded:
                self.assertIn(method, ('GET', 'POST'))
                self.assertNotIn('?', path)
                self.assertIsInstance(path, str)

            # Nothing sensitive leaks into the log, stderr, or the fixture data.
            flat = '|'.join('%s %s' % (m, p) for m, p in recorded)
            for secret in (commerce.AUTH_VALUE, commerce.TRADE_NO,
                           commerce.COUPON_CODE, 'fixture-idem-secret',
                           'Bearer', 'trade_no=', 'Authorization'):
                self.assertNotIn(secret, flat, secret)
            for secret in (commerce.AUTH_VALUE, 'fixture-idem-secret',
                           commerce.COUPON_CODE):
                self.assertNotIn(secret, buffer.getvalue(), secret)

            # Business responses never carry the auth value.
            status, body = self._request(server, 'GET',
                                         '/api/v1/user/order/getPaymentMethod',
                                         headers=self._auth())
            self.assertNotIn(commerce.AUTH_VALUE.encode('utf-8'), body)
        finally:
            self._stop(server, thread)


if __name__ == '__main__':
    unittest.main(verbosity=2)