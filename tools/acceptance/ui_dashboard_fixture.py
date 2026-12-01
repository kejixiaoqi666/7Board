"""7Board dashboard acceptance fixture (--side reference|candidate).

Loopback-only visual fixture for the logged-in dashboard pages: reuses the
existing reference and candidate servers read-only (import, never edited) and
only adds (a) an isolated head injection that fakes a session and (b) a fixed
whitelist of /api/v1 business endpoints so both dashboards render real data.

Inherited and unchanged:
  - ui_reference_server.Handler           -> DashboardReferenceHandler
      upstream read-only reference assets/routes/env.js, POST disabled except
      /__fixture_stop, reference background svg included.
  - ui_matrix_server.CandidateMatrixHandler / ui_account_fixture.FixtureServer
      -> DashboardCandidateHandler
      7Board account mock + read-only dist serving (js/css/html only, strictly
      contained, symlinks rejected, no listing) + /__fixture_stats + stop.

Session faking (served HTML head only; files on disk untouched):
  reference: localStorage VUE_NAIVE_ACCESS_TOKEN and VUE_NAIVE_LOCALE. The
             reference storage layer resolves keys as
             `(Vue_Naive_<key>)`.toUpperCase() and persists
             JSON.stringify({value, time, expire: null}) wrappers; the fixture
             writes that exact shape with the fictional value
             'Bearer fixture-dashboard-session' and locale 'zh-CN' (both
             verified against the reference bundle; the stored locale value is
             a BCP-47 code).
  candidate: sessionStorage auth_data='Bearer fixture-dashboard-session'
             (the key AuthPage.vue writes on login).

Business GET /api/v1 whitelist (fixed exact paths, never any /api wildcard):
  reference code-0 envelope, candidate success envelope (same data both sides):
    /user/info  /user/getSubscribe  /user/getStat  /user/server/fetch
    /user/order/fetch  /user/comm/config  /guest/comm/config
  bare JSON (both sides):
    /user/notice/fetch -> {"data": [], "total": 0}
    /auth/me -> AccountSummary (SDK shape), /user/subscription/link ->
    {"token", "subscription_url"} (subscription_url points only at
    /api/v1/client/subscribe?token=fixture-subscription, which is served as a
    static placeholder, never requested for real and never printed).

Business POST: only /api/v1/auth/logout -> {"revoked": true}; every other POST
is 405 (fixture control /__fixture_stop is inherited). Loopback only
(127.0.0.1), standard library only, no outbound traffic, no secrets, request
bodies and query strings are never logged or stored.
"""
import argparse
import json
import os
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import ui_account_fixture
import ui_matrix_server as matrix
import ui_reference_server

# --- path spaces -------------------------------------------------------------

PROJECT_ROOT = Path(__file__).resolve().parents[2]
DIST_ROOT = PROJECT_ROOT / 'frontends' / 'user' / 'dist'
DIST_INDEX = DIST_ROOT / 'index.html'
DIST_ASSETS = DIST_ROOT / 'assets'

# --- fictional dashboard session (fixture only, never real) ------------------

AUTH_DATA = 'Bearer fixture-dashboard-session'
USER_EMAIL = 'dashboard@example.test'
SUB_TOKEN = 'fixture-subscription'
SUBSCRIBE_ENDPOINT = '/api/v1/client/subscribe'
SUBSCRIBE_URL = SUBSCRIBE_ENDPOINT + '?token=' + SUB_TOKEN
# Fixed valid v4 uuid, variant 8; never reused for any real account.
FIXED_UUID = '3f8b6b9e-9c6f-4b2e-8a3d-5e7c1f0a9b2c'
# 1 GiB / 4 GiB / 100 GiB (active subscription traffic figures).
U_1GIB = 1 * 1024 * 1024 * 1024
D_4GIB = 4 * 1024 * 1024 * 1024
T_100GIB = 100 * 1024 * 1024 * 1024

REFERENCE_AUTH_SCRIPT = (
    "/* 7Board ui-dashboard acceptance fixture: isolated session+locale "
    "injection. The reference storage layer reads keys as "
    "`${prefix}${key}`.toUpperCase() and stores JSON.stringify({value, time, "
    "expire}) wrappers, so the fixture writes exactly that shape. */\n"
    "(function () {\n"
    "  'use strict';\n"
    "  try {\n"
    "    localStorage.setItem('VUE_NAIVE_ACCESS_TOKEN', JSON.stringify({\n"
    "      value: 'Bearer fixture-dashboard-session', time: Date.now(), "
    "expire: null\n"
    "    }));\n"
    "    localStorage.setItem('VUE_NAIVE_LOCALE', JSON.stringify({\n"
    "      value: 'zh-CN', time: Date.now(), expire: null\n"
    "    }));\n"
    "  } catch (e) { /* never break the page */ }\n"
    "})();\n"
).encode('utf-8')

CANDIDATE_AUTH_SCRIPT = (
    "/* 7Board ui-dashboard acceptance fixture: isolated session injection. */\n"
    "(function () {\n"
    "  'use strict';\n"
    "  try {\n"
    "    sessionStorage.setItem('auth_data', "
    "'Bearer fixture-dashboard-session');\n"
    "  } catch (e) { /* never break the page */ }\n"
    "})();\n"
).encode('utf-8')

AUTH_SCRIPTS = {'reference': REFERENCE_AUTH_SCRIPT, 'candidate': CANDIDATE_AUTH_SCRIPT}

# --- fixture payloads ---------------------------------------------------------

# UserInfo for GET /user/info: every field of the SDK type (mirrors
# xboard_user.rs 22-71). active/empty differ only in plan_id / uuid.
USER_INFO = {
    'email': USER_EMAIL,
    'transfer_enable': T_100GIB,
    'last_login_at': 1700000000,
    'created_at': 1700000000,
    'banned': 0,
    'remind_expire': 0,
    'remind_traffic': 0,
    'expired_at': None,
    'balance': 0,
    'commission_balance': 0,
    'commission_rate': None,
    'telegram_id': None,
    'avatar_url': None,
    'discount': None,
}


def _info_payload(scenario):
    data = dict(USER_INFO)
    if scenario == 'active':
        data['plan_id'] = 1
        data['uuid'] = FIXED_UUID
    else:
        data['plan_id'] = None
        data['uuid'] = None
    return data


def _subscribe_payload(scenario):
    if scenario == 'active':
        return {
            'plan_id': 1,
            'plan': {'name': '标准订阅'},
            'u': U_1GIB,
            'd': D_4GIB,
            'transfer_enable': T_100GIB,
            'expired_at': None,
            'next_reset_at': None,
            'email': USER_EMAIL,
            'uuid': FIXED_UUID,
            'token': SUB_TOKEN,
            'device_limit': None,
            'speed_limit': None,
            'subscribe_url': SUBSCRIBE_URL,
            'reset_day': None,
        }
    return {
        'plan_id': None,
        'plan': None,
        'u': 0,
        'd': 0,
        'transfer_enable': 0,
        'expired_at': None,
        'next_reset_at': None,
        'email': USER_EMAIL,
        'uuid': None,
        'token': SUB_TOKEN,
        'device_limit': None,
        'speed_limit': None,
        'subscribe_url': SUBSCRIBE_URL,
        'reset_day': None,
    }


FIXTURE_NODES = [
    {'id': 1, 'name': 'fixture-node-a', 'type': 'vmess', 'version': None,
     'rate': 1.0, 'tags': [], 'is_online': 2, 'last_check_at': 1700000000,
     'cache_key': 'fixture-node-a'},
    {'id': 2, 'name': 'fixture-node-b', 'type': 'hysteria', 'version': 2,
     'rate': 1.0, 'tags': [], 'is_online': 0, 'last_check_at': None,
     'cache_key': 'fixture-node-b'},
]


def _me_payload():
    # AccountSummary shape (user_account.rs 210-240), bare JSON.
    return {
        'id': 'fixture-dashboard-user',
        'email': USER_EMAIL,
        'status': 1,
        'is_admin': False,
        'balance_minor': 0,
        'traffic_limit_bytes': T_100GIB,
        'traffic_used_bytes': U_1GIB + D_4GIB,
        'expires_at': None,
    }


def _link_payload():
    # SubscriptionLink shape, bare JSON; the URL is the fictional endpoint.
    return {'token': SUB_TOKEN, 'subscription_url': SUBSCRIBE_URL}


def _comm_config(base):
    # Reuse each side's own guest config and only add the display-required
    # fields; nothing else is fabricated.
    cfg = dict(base)
    cfg.update({'currency': 'CNY', 'currency_symbol': '¥', 'withdraw_close': 1})
    return cfg


REFERENCE_GUEST_BASE = {
    'tos_url': None, 'is_email_verify': 0, 'is_invite_force': 0,
    'email_whitelist_suffix': 0, 'is_captcha': 0, 'is_recaptcha': 0,
    'captcha_type': 'recaptcha', 'recaptcha_site_key': None,
    'recaptcha_v3_site_key': None, 'recaptcha_v3_score_threshold': 0.5,
    'turnstile_site_key': None, 'app_description': 'Xboard',
    'app_url': None, 'logo': None,
}

BUSINESS_GET = frozenset({
    '/api/v1/user/info',
    '/api/v1/user/getSubscribe',
    '/api/v1/user/getStat',
    '/api/v1/user/server/fetch',
    '/api/v1/user/order/fetch',
    '/api/v1/user/notice/fetch',
    '/api/v1/user/comm/config',
    '/api/v1/guest/comm/config',
    '/api/v1/auth/me',
    '/api/v1/user/subscription/link',
})


def _business_get_payload(path, scenario):
    """Return (bare_json_payload) or (envelope_data) for the whitelist; the
    caller decides the envelope. None means 'not a business GET'."""
    if path == '/api/v1/user/info':
        return _info_payload(scenario)
    if path == '/api/v1/user/getSubscribe':
        return _subscribe_payload(scenario)
    if path == '/api/v1/user/getStat':
        return [0, 0, 0]
    if path == '/api/v1/user/server/fetch':
        return FIXTURE_NODES
    if path == '/api/v1/user/order/fetch':
        return []
    if path == '/api/v1/user/notice/fetch':
        return {'data': [], 'total': 0}  # bare on both sides
    if path in ('/api/v1/user/comm/config', '/api/v1/guest/comm/config'):
        return _comm_config(REFERENCE_GUEST_BASE)
    if path == '/api/v1/auth/me':
        return _me_payload()  # bare
    if path == '/api/v1/user/subscription/link':
        return _link_payload()  # bare
    return None


# --- isolated head injection (served bytes only) ------------------------------

def _inject_auth_script(html, side):
    """Insert exactly one head <script> before any upstream bundle runs.
    Operates on the served bytes only; files on disk stay untouched. If no
    <head> is found the script is simply prepended."""
    script = b'<script>\n' + AUTH_SCRIPTS[side] + b'</script>'
    head_at = html.lower().find(b'<head')
    if head_at != -1:
        tag_end = html.find(b'>', head_at)
        pos = (tag_end + 1) if tag_end != -1 else head_at + len(b'<head')
    else:
        pos = 0
    return html[:pos] + script + html[pos:]


# --- reference side -----------------------------------------------------------

class DashboardReferenceHandler(matrix.ReferenceMatrixHandler):
    """Reference side: inherited read-only upstream behaviour plus the business
    GET whitelist, /auth/logout, and the isolated session+locale injection on
    HTML responses only."""

    def do_GET(self):
        path = urlsplit(self.path).path
        if path in BUSINESS_GET:
            payload = _business_get_payload(path, self._scenario())
            if payload is not None:
                if path == '/api/v1/user/notice/fetch':
                    return self.json(payload)
                if path in ('/api/v1/auth/me', '/api/v1/user/subscription/link'):
                    return self.json(payload)
                return self.json({'code': 0, 'message': 'success', 'data': payload})
            # fall through (defensive: unreachable for whitelist paths)
        if path == SUBSCRIBE_ENDPOINT:
            return self._serve_subscription()
        return super().do_GET()

    def do_POST(self):
        path = urlsplit(self.path).path
        if path == '/api/v1/auth/logout':
            return self.json({'revoked': True})
        return super().do_POST()  # /__fixture_stop inherited; else 405

    def respond(self, body, content_type, status=200):
        if content_type == 'text/html; charset=utf-8' and body:
            body = _inject_auth_script(body, 'reference')
        return super().respond(body, content_type, status)

    def _scenario(self):
        return getattr(self.server, 'scenario', 'active')

    def _serve_subscription(self):
        query = parse_qs(urlsplit(self.path).query)
        token = query.get('token')
        if not token or token[0] != SUB_TOKEN:
            return self.json({'message': 'Reference fixture subscription not found'}, 404)
        body = ('7Board fixture subscription placeholder\n'
                '（虚构端点，不发起真实请求，不记录）。').encode('utf-8')
        return self.respond(body, 'text/plain; charset=utf-8')


# --- candidate side -----------------------------------------------------------

class DashboardCandidateHandler(matrix.CandidateMatrixHandler):
    """Candidate side: inherited account mock + read-only dist serving plus the
    business GET whitelist, /auth/logout, and the isolated session injection on
    HTML responses only."""

    def do_GET(self):
        path = urlsplit(self.path).path
        try:
            if path in BUSINESS_GET:
                self.server.bump('requests', 'GET ' + path)
                payload = _business_get_payload(path, self._scenario())
                if payload is None:  # defensive
                    self._internal_error()
                    return
                if path == '/api/v1/user/notice/fetch':
                    self._send_json(payload)
                    return
                if path in ('/api/v1/auth/me', '/api/v1/user/subscription/link'):
                    self._send_json(payload)
                    return
                self._success('success', payload)
                return
            if path == SUBSCRIBE_ENDPOINT:
                self.server.bump('requests', 'GET ' + SUBSCRIBE_ENDPOINT)
                self._serve_subscription()
                return
            body, mime = self._resolve_dist_file(path)
            if body is not None:
                self._respond_file(body, mime)
                return
        except Exception:
            self._internal_error()
            return
        super().do_GET()  # passport paths, /__fixture_stats, 404s stay inherited

    def do_POST(self):
        path = urlsplit(self.path).path
        if path == '/__fixture_stop':
            return super().do_POST()  # inherited stop
        if path == '/api/v1/auth/logout':
            self._send_json({'revoked': True})
            return
        self._fail('method_not_allowed')  # 405 for every other business POST

    def _respond_file(self, body, mime, status=200):
        if mime == 'text/html; charset=utf-8' and body:
            body = _inject_auth_script(body, 'candidate')
        return super()._respond_file(body, mime, status)

    def _scenario(self):
        return getattr(self.server, 'scenario', 'active')

    def _serve_subscription(self):
        query = parse_qs(urlsplit(self.path).query)
        token = query.get('token')
        if not token or token[0] != SUB_TOKEN:
            self._fail('not_found')
            return
        body = ('7Board fixture subscription placeholder\n'
                '（虚构端点，不发起真实请求，不记录）。').encode('utf-8')
        self.send_response(200)
        self.send_header('Content-Type', 'text/plain; charset=utf-8')
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        self.end_headers()
        try:
            self.wfile.write(body)
        except (ConnectionError, OSError):
            pass  # client went away; nothing else to do


# --- entry point ---------------------------------------------------------------

def main():
    parser = argparse.ArgumentParser(
        description='7Board dashboard loopback fixture: reference vs candidate '
                    'logged-in dashboard with an isolated session injection '
                    '(acceptance, read-only, 127.0.0.1)')
    parser.add_argument('--side', required=True, choices=('reference', 'candidate'),
                        help='reference = unmodified upstream fixture; candidate = '
                             'built frontends/user/dist plus the account mock')
    parser.add_argument('--port', type=int, default=0,
                        help='TCP port on 127.0.0.1 (default 0 = ephemeral)')
    parser.add_argument('--color-scheme', choices=('light', 'dark'), default=None,
                        help='force standalone (prefers-color-scheme: light|dark) '
                             'queries via the inherited isolated media overlay '
                             '(default: media queries untouched)')
    parser.add_argument('--scenario', choices=('active', 'empty'), default='active',
                        help='dashboard data scenario: active subscription or '
                             'empty (plan_id/plan null)')
    args = parser.parse_args()

    if args.side == 'reference':
        server = ThreadingHTTPServer(('127.0.0.1', args.port),
                                     DashboardReferenceHandler)
    else:
        server = ui_account_fixture.FixtureServer(('127.0.0.1', args.port))
        server.RequestHandlerClass = DashboardCandidateHandler
    server.scenario = args.scenario
    server.color_scheme = args.color_scheme

    print(json.dumps({
        'url': 'http://127.0.0.1:%d' % server.server_port,
        'kind': 'ui-dashboard-visual-fixture',
        'side': args.side,
        'scenario': args.scenario,
        'color_scheme': args.color_scheme,
    }), flush=True)

    try:
        server.serve_forever()
    finally:
        server.server_close()


if __name__ == '__main__':
    main()
