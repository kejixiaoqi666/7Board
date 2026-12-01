"""Loopback-only mock of the 7Board public account API (guest config + passport).

Acceptance fixture. Never contacts a live panel, never sends email, never
registers real accounts and never reads secret configuration. Binds to
127.0.0.1 only and uses the Python standard library exclusively.

Contract (aligned with frontends/packages/api/src/index.ts and
tools/acceptance/ui_reference_server.py):

  GET  /api/v1/guest/comm/config              -> GuestConfig data
  POST /api/v1/passport/auth/login            -> AuthSession data
  POST /api/v1/passport/auth/register         -> AuthSession data
  POST /api/v1/passport/auth/forget           -> data: true
  POST /api/v1/passport/comm/sendEmailVerify  -> data: true

  success envelope: {"status": "success", "message": str, "data": <shape>, "error": null}
  failure envelope: {"status": "fail", "message": <safe Chinese>, "data": null, "error": <code>}

  POST bodies must be JSON objects <= 8192 bytes and must carry a fictional
  email in the @example.test domain. email=reject@example.test always returns
  HTTP 422. No request input is ever logged or stored.

Fixture control:
  GET  /__fixture_stats -> per-endpoint counters only (no inputs)
  POST /__fixture_stop  -> shut the loopback server down
"""
import argparse
import json
import socket
import sys
import threading
from collections import defaultdict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

MAX_BODY_BYTES = 8192
ALLOWED_SUFFIX = '@example.test'
REJECT_EMAIL = 'reject@example.test'
BODY_READ_TIMEOUT_SECONDS = 5.0

# GuestConfig for GET /api/v1/guest/comm/config. Captcha / email verify /
# invite are all disabled by default; description follows the Xboard backend.
GUEST_CONFIG = {
    'tos_url': None,
    'is_email_verify': 0,
    'is_invite_force': 0,
    'email_whitelist_suffix': 0,
    'is_captcha': 0,
    'is_recaptcha': 0,
    'captcha_type': 'recaptcha',
    'recaptcha_site_key': None,
    'recaptcha_v3_site_key': None,
    'recaptcha_v3_score_threshold': 0.5,
    'turnstile_site_key': None,
    'app_description': 'Xboard',
    'app_url': None,
    'logo': None,
}

ENDPOINTS = (
    'GET /api/v1/guest/comm/config',
    'POST /api/v1/passport/auth/login',
    'POST /api/v1/passport/auth/register',
    'POST /api/v1/passport/auth/forget',
    'POST /api/v1/passport/comm/sendEmailVerify',
)

ACCOUNT_POST_PATHS = (
    '/api/v1/passport/auth/login',
    '/api/v1/passport/auth/register',
    '/api/v1/passport/auth/forget',
    '/api/v1/passport/comm/sendEmailVerify',
)

# reject code -> (HTTP status, safe Chinese message)
REJECT_MESSAGES = {
    'unsupported_transfer_encoding': (400, '不支持的传输编码'),
    'missing_content_length': (411, '缺少 Content-Length'),
    'invalid_content_length': (400, '无效的 Content-Length'),
    'payload_too_large': (413, '请求体超过 8192 字节上限'),
    'incomplete_body': (400, '请求体不完整'),
    'invalid_json': (400, '请求体必须是有效的 JSON 对象'),
    'empty_email': (422, '邮箱不能为空'),
    'invalid_email_domain': (422, '仅接受虚构邮箱域 @example.test'),
    'reject_email': (422, '该邮箱被 fixture 拒绝，无法完成请求'),
    'not_found': (404, 'fixture 未提供该路径'),
    'method_not_allowed': (405, 'fixture 不支持该方法'),
    'internal_error': (500, 'fixture 内部错误'),
}

# Input-shaped rejections (counted in /__fixture_stats); routing errors are not.
REJECT_CODES = frozenset(REJECT_MESSAGES) - {'not_found', 'method_not_allowed', 'internal_error'}


class FixtureServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, address):
        super().__init__(address, Handler)
        self.request_seq = 0
        self.stats = defaultdict(lambda: defaultdict(int))
        self.stats_lock = threading.Lock()

    def bump(self, category, key):
        with self.stats_lock:
            self.stats[category][key] += 1

    def next_token_id(self):
        with self.stats_lock:
            n = self.request_seq
            self.request_seq += 1
            return n


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        # Request line only (method + path). Request bodies and query strings
        # are never logged.
        parts = str(args[0]).split(' ') if args else []
        method = parts[0] if parts else (self.command or '?')
        path = urlsplit(parts[1]).path if len(parts) > 1 else (self.path or '?')
        status = str(args[1]) if len(args) > 1 else '?'
        sys.stderr.write('[fixture] %s %s -> %s\n' % (method, path, status))

    # ---- response helpers -------------------------------------------------

    def _send_json(self, payload, status=200):
        body = json.dumps(payload, ensure_ascii=False, separators=(',', ':')).encode('utf-8')
        self.send_response(status)
        self.send_header('Content-Type', 'application/json; charset=utf-8')
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        self.send_header('Content-Security-Policy', "default-src 'none'; connect-src 'self'; frame-ancestors 'none'")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (ConnectionError, OSError):
            pass  # client went away; nothing else to do

    def _success(self, message, data):
        self._send_json({'status': 'success', 'message': message, 'data': data, 'error': None})

    def _fail(self, code):
        status, message = REJECT_MESSAGES[code]
        if code in REJECT_CODES:
            self.server.bump('rejects', code)
        self._send_json({'status': 'fail', 'message': message, 'data': None, 'error': code}, status)

    def _internal_error(self):
        self._send_json({'status': 'fail', 'message': REJECT_MESSAGES['internal_error'][1],
                         'data': None, 'error': 'internal_error'}, 500)

    # ---- body / email validation ------------------------------------------

    def _read_body(self):
        """Read at most MAX_BODY_BYTES bytes and parse them as a JSON object.

        Returns (payload_dict, None) on success, (None, reject_code) otherwise.
        """
        transfer = (self.headers.get('Transfer-Encoding') or '').lower()
        if transfer and transfer != 'identity':
            return None, 'unsupported_transfer_encoding'
        raw_length = self.headers.get('Content-Length')
        if raw_length is None:
            return None, 'missing_content_length'
        try:
            size = int(raw_length.strip())
        except ValueError:
            return None, 'invalid_content_length'
        if size < 0 or size > MAX_BODY_BYTES:
            return None, 'payload_too_large'
        try:
            self.connection.settimeout(BODY_READ_TIMEOUT_SECONDS)
            raw = self.rfile.read(size)
        except (socket.timeout, OSError):
            return None, 'incomplete_body'
        if len(raw) != size:
            return None, 'incomplete_body'
        try:
            payload = json.loads(raw.decode('utf-8'))
        except (UnicodeDecodeError, ValueError):
            return None, 'invalid_json'
        if not isinstance(payload, dict):
            return None, 'invalid_json'
        return payload, None

    def _email_fail_code(self, payload):
        email = payload.get('email')
        if not isinstance(email, str) or not email:
            return 'empty_email'
        if not email.endswith(ALLOWED_SUFFIX):
            return 'invalid_email_domain'
        if email == REJECT_EMAIL:
            return 'reject_email'
        return None

    # ---- fixture shapes ---------------------------------------------------

    def _session(self):
        n = self.server.next_token_id()
        token = 'fixture-token-%08d-7board-acceptance' % n
        return {'token': token, 'auth_data': 'Bearer %s' % token, 'is_admin': False}

    def _stats_payload(self):
        with self.server.stats_lock:
            requests = {ep: self.server.stats['requests'].get(ep, 0) for ep in ENDPOINTS}
            rejects = dict(self.server.stats['rejects'])
        return {'kind': 'sevenboard-account-api-loopback-fixture',
                'requests': requests, 'rejects': rejects}

    def _handle_account(self, path):
        if path == '/api/v1/passport/auth/login':
            self._success('success', self._session())
        elif path == '/api/v1/passport/auth/register':
            self._success('success', self._session())
        elif path == '/api/v1/passport/auth/forget':
            self._success('重置邮件已发送（fixture 模拟，未实际发送）', True)
        elif path == '/api/v1/passport/comm/sendEmailVerify':
            self._success('验证邮件已发送（fixture 模拟，未实际发送）', True)

    # ---- HTTP handlers ----------------------------------------------------

    def do_GET(self):
        path = urlsplit(self.path).path
        try:
            if path == '/api/v1/guest/comm/config':
                self.server.bump('requests', 'GET /api/v1/guest/comm/config')
                config = dict(GUEST_CONFIG)
                if getattr(self.server, 'terms_enabled', False):
                    config['tos_url'] = '/fixture-terms'
                self._success('success', config)
                return
            if path.startswith('/api/v1/passport/'):
                self._fail('method_not_allowed')
                return
            if path == '/__fixture_stats':
                self._send_json(self._stats_payload())
                return
            self._fail('not_found')
        except Exception:
            self._internal_error()

    def do_POST(self):
        path = urlsplit(self.path).path
        try:
            if path == '/__fixture_stop':
                self._send_json({'stopped': True})
                threading.Thread(target=self.server.shutdown, daemon=True).start()
                return
            if path in ACCOUNT_POST_PATHS:
                payload, code = self._read_body()
                if code is not None:
                    self._fail(code)
                    return
                email_code = self._email_fail_code(payload)
                if email_code is not None:
                    self._fail(email_code)
                    return
                self.server.bump('requests', 'POST %s' % path)
                self._handle_account(path)
                return
            self._fail('not_found')
        except Exception:
            self._internal_error()


def main():
    parser = argparse.ArgumentParser(
        description='7Board public account API loopback fixture (acceptance mock)')
    parser.add_argument('--port', type=int, default=0,
                        help='TCP port to bind on 127.0.0.1 (default 0 = ephemeral)')
    parser.add_argument('--terms', action='store_true',
                        help='register page TOS link points at same-origin /fixture-terms')
    args = parser.parse_args()
    server = FixtureServer(('127.0.0.1', args.port))
    server.terms_enabled = args.terms
    print(json.dumps({'url': 'http://127.0.0.1:%d' % server.server_port,
                      'kind': 'sevenboard-account-api-loopback-fixture'}), flush=True)
    try:
        server.serve_forever()
    finally:
        server.server_close()


if __name__ == '__main__':
    main()
