"""Loopback-only, read-only XBoard visual fixture; never contacts a live panel.

Fixed root and asset files are read through a symlink/junction-safe helper: the
real path must equal the plain absolute path (no link in any path component)
and the real file must be a regular file inside the reference tree, otherwise
the request falls through to the usual 404. URL surface is unchanged.
"""
import argparse
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

REFERENCE = Path('../xboard-reference-r35/theme/Xboard')
ASSETS = {
    '/assets/umi.js': ('assets/umi.js', 'text/javascript; charset=utf-8'),
    '/assets/images/background.svg': ('assets/images/background.svg', 'image/svg+xml'),
}
ROUTES = {'/', '/index.html', '/login', '/register', '/forgetpassword', '/dashboard', '/404'}


def _read_reference_file(relative):
    """Read one fixed reference file relative to REFERENCE without following
    symlinks/junctions. Returns bytes, or None when the path cannot be served:
    any path component (ancestor, directory, or the file itself) that is a
    link, a real target outside the reference tree, or a directory/missing
    file all yield None. Only ever called with the fixed names from ROUTES
    ('index.html') and ASSETS, so no URL surface is added; None becomes the
    usual 404 response."""
    try:
        candidate = REFERENCE / relative
        real = os.path.realpath(str(candidate))
        if os.path.normcase(real) != os.path.normcase(os.path.abspath(str(candidate))):
            return None  # a symlink/junction is somewhere in the path: rejected
        root_real = os.path.normcase(os.path.realpath(str(REFERENCE)))
        rr = os.path.normcase(real)
        if rr != root_real and not rr.startswith(root_real + os.sep):
            return None  # escaped the reference tree
        if not os.path.isfile(real):
            return None  # missing, or a directory (never served)
        with open(real, 'rb') as fh:
            return fh.read()
    except (OSError, ValueError):
        return None  # bounded: any anomaly falls through to the caller's 404


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def respond(self, body, content_type, status=200):
        self.send_response(status)
        self.send_header('Content-Type', content_type)
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        # unsafe-eval is confined to the unmodified upstream reference fixture.
        self.send_header('Content-Security-Policy', "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self' https://api.iconify.design https://api.simplesvg.com https://api.unisvg.com; frame-src 'none'; form-action 'self'; base-uri 'self'")
        self.end_headers()
        self.wfile.write(body)

    def json(self, value, status=200):
        self.respond(json.dumps(value, ensure_ascii=False).encode(), 'application/json; charset=utf-8', status)

    def do_GET(self):
        path = urlsplit(self.path).path
        if path in ROUTES:
            body = _read_reference_file('index.html')
            if body is None:
                return self.json({'message': 'Reference fixture path not found'}, 404)
            return self.respond(body, 'text/html; charset=utf-8')
        if path in ASSETS:
            relative, mime = ASSETS[path]
            body = _read_reference_file(relative)
            if body is None:
                return self.json({'message': 'Reference fixture path not found'}, 404)
            return self.respond(body, mime)
        if path == '/env.js':
            settings = {'title': 'Xboard', 'description': 'Xboard', 'assets_path': '/assets',
                        'theme': {'color': 'default'}, 'version': '0.1.1-dev',
                        'background_url': '', 'logo': ''}
            body = 'window.routerBase = "/"; window.settings = ' + json.dumps(settings) + ';'
            return self.respond(body.encode(), 'text/javascript; charset=utf-8')
        if path == '/api/v1/guest/comm/config':
            return self.json({'code': 0, 'message': 'success', 'data': {
                'tos_url': '/fixture-terms' if getattr(self.server, 'terms_enabled', False) else None,
                'is_email_verify': 0, 'is_invite_force': 0,
                'email_whitelist_suffix': 0, 'is_captcha': 0, 'is_recaptcha': 0,
                'captcha_type': 'recaptcha', 'recaptcha_site_key': None,
                'recaptcha_v3_site_key': None, 'recaptcha_v3_score_threshold': 0.5,
                'turnstile_site_key': None, 'app_description': 'Xboard',
                'app_url': None, 'logo': None}})
        if path.startswith('/api/'):
            return self.json({'message': 'Unauthenticated visual fixture'}, 401)
        return self.json({'message': 'Reference fixture path not found'}, 404)

    def do_POST(self):
        if urlsplit(self.path).path == '/__fixture_stop':
            # The shutdown thread must start even if writing the response fails
            # (client gone mid-write); the exception is not swallowed here and
            # still propagates to the framework's usual error handling.
            try:
                self.json({'stopped': True})
            finally:
                threading.Thread(target=self.server.shutdown, daemon=True).start()
            return
        # No credentials or form bodies are read, logged, stored or forwarded.
        self.json({'message': 'Read-only visual reference; submission disabled'}, 405)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--port', type=int, default=0)
    parser.add_argument('--terms', action='store_true',
                        help='register page TOS link points at same-origin /fixture-terms')
    args = parser.parse_args()
    server = ThreadingHTTPServer(('127.0.0.1', args.port), Handler)
    server.terms_enabled = args.terms
    print(json.dumps({'url': f'http://127.0.0.1:{server.server_port}',
                      'kind': 'upstream-read-only-public-ui-fixture'}), flush=True)
    try:
        server.serve_forever()
    finally:
        server.server_close()


if __name__ == '__main__':
    main()
