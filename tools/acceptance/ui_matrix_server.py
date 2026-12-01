"""7Board UI matrix acceptance fixture (single script, --side reference|candidate).

Serves a loopback-only visual matrix for acceptance: one switch selects either
the unmodified upstream reference UI or the built 7Board candidate UI. The
sibling fixtures are reused through plain Python imports (read-only) and are
never edited here:

  - ui_reference_server.Handler -> ReferenceMatrixHandler
      upstream read-only public UI fixture (assets + routes + guest config,
      POST disabled except /__fixture_stop).
  - ui_account_fixture.Handler  -> CandidateMatrixHandler
      7Board account API mock plus read-only serving of the built
      frontends/user/dist/index.html and files under dist/assets (JS/CSS/HTML
      only, strictly contained, symlinks rejected, no directory listing).

Loopback only (binds 127.0.0.1). Standard library only. No outbound traffic,
no secrets, no email, no real API, no locale/password injection, request bodies
and query strings are never logged or stored.

Matrix switches (same for both sides, guest-config overlays only):
  --email-verify        -> guest config is_email_verify = 1
  --invite-force        -> guest config is_invite_force = 1
  --suffixes            -> guest config email_whitelist_suffix = [str,...];
                           only the fictional domains example.test and
                           alt.example.test are accepted, never an arbitrary
                           network address
  --terms               -> guest config tos_url = /fixture-terms

Optional --color-scheme light|dark injects one isolated head script (inserted
before any upstream bundle/module runs) that forces results for standalone
(prefers-color-scheme: light|dark) queries only; compound or negated media
queries (e.g. 'screen and (prefers-color-scheme: dark)' or 'not (...)') are
NOT overridden and every other matchMedia query proxies the original
implementation. add/removeListener, add/removeEventListener and dispatchEvent
stay compatible. The console/global marker states explicitly that this is an
isolated media-preference injection, not a system setting, and the font/DOM/CSS
and the files on disk (dist bundles, reference assets) are never modified.
Default (flag absent): media queries left completely untouched.

Fixture control is inherited and unchanged: GET /__fixture_stats on the
candidate side, POST /__fixture_stop on both sides. Counters come from the real
fixture code; nothing is faked.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
from urllib.parse import unquote, urlsplit

import ui_account_fixture
import ui_reference_server

# --- path spaces ------------------------------------------------------------

PROJECT_ROOT = Path(__file__).resolve().parents[2]
DIST_ROOT = PROJECT_ROOT / 'frontends' / 'user' / 'dist'
DIST_INDEX = DIST_ROOT / 'index.html'
DIST_ASSETS = DIST_ROOT / 'assets'

# Candidate side serves only these content types, and only under these two
# path spaces: the root index (fixed names, no user input) and dist/assets/*.
STATIC_MIME = {
    '.js': 'text/javascript; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.html': 'text/html; charset=utf-8',
}

# Mirrors the reference fixture's own header so both sides behave identically.
CSP = ("default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval'; "
       "style-src 'self' 'unsafe-inline'; img-src 'self' data:; "
       "font-src 'self' data:; connect-src 'self' https://api.iconify.design "
       "https://api.simplesvg.com https://api.unisvg.com; frame-src 'none'; "
       "form-action 'self'; base-uri 'self'")

# --- matrix switches ---------------------------------------------------------

ALLOWED_SUFFIXES = ('example.test', 'alt.example.test')


def _normalize_suffixes(value, parser):
    """--suffixes enables email_whitelist_suffix; only the two fictional domains
    are ever accepted, so no arbitrary network address can reach the config."""
    if value is None:
        return None
    parts = [p.strip().lower() for p in value.split(',') if p.strip()]
    for part in parts:
        if part not in ALLOWED_SUFFIXES:
            parser.error('--suffixes accepts only %s; got %r'
                         % (' / '.join(ALLOWED_SUFFIXES), part))
    return parts or None


def _guest_config_overlay(server):
    """Base guest config (identical for both sides) plus switch-driven
    overrides: is_email_verify, is_invite_force, email_whitelist_suffix, tos_url."""
    cfg = dict(ui_account_fixture.GUEST_CONFIG)
    if getattr(server, 'email_verify_enabled', False):
        cfg['is_email_verify'] = 1
    if getattr(server, 'invite_force_enabled', False):
        cfg['is_invite_force'] = 1
    suffixes = getattr(server, 'suffixes', None)
    if suffixes:
        cfg['email_whitelist_suffix'] = list(suffixes)
    if getattr(server, 'terms_enabled', False):
        cfg['tos_url'] = '/fixture-terms'
    return cfg


# --- isolated media-preference injection -------------------------------------

MEDIA_PREFERENCE_TEMPLATE = (
    "/* 7Board ui-matrix acceptance fixture: isolated media-preference override. */\n"
    "(function () {\n"
    "  'use strict';\n"
    "  try {\n"
    "    var originalMatchMedia = window.matchMedia;\n"
    "    if (typeof originalMatchMedia !== 'function') { return; }\n"
    "    var forcedScheme = __SCHEME_JSON__;\n"
    "    window.__7BoardUIMatrixMediaOverride__ = {\n"
    "      kind: 'fixture-isolated-media-preference',\n"
    "      scheme: forcedScheme,\n"
    "      note: 'UI-only simulation; system color-scheme setting is untouched'\n"
    "    };\n"
    "    function makeQueryList(query, matches) {\n"
    "      return {\n"
    "        media: String(query),\n"
    "        matches: matches,\n"
    "        onchange: null,\n"
    "        addListener: function () { return this; },\n"
    "        removeListener: function () { return this; },\n"
    "        addEventListener: function () { return this; },\n"
    "        removeEventListener: function () { return this; },\n"
    "        dispatchEvent: function () { return true; }\n"
    "      };\n"
    "    }\n"
    "    // Only a standalone '(prefers-color-scheme: light|dark)' query is\n"
    "    // overridden here (case-insensitive, whitespace tolerant). Compound or\n"
    "    // negated queries such as '... and (min-width: ...)' or 'not (...)':\n"
    "    // the injection cannot evaluate them, so they are NOT overridden and\n"
    "    // fall through to the original implementation unchanged.\n"
    "    var standaloneScheme = /^\\s*\\(\\s*prefers-color-scheme\\s*:\\s*(light|dark)\\s*\\)\\s*$/i;\n"
    "    window.matchMedia = function (query) {\n"
    "      var m = standaloneScheme.exec(String(query));\n"
    "      if (m) {\n"
    "        var matches = (m[1].toLowerCase() === 'dark')\n"
    "          ? (forcedScheme === 'dark')\n"
    "          : (forcedScheme === 'light');\n"
    "        return makeQueryList(query, matches);\n"
    "      }\n"
    "      return originalMatchMedia.call(window, query);\n"
    "    };\n"
    "    if (window.console && typeof window.console.info === 'function') {\n"
    "      window.console.info('[fixture] isolated media-preference override active: prefers-color-scheme=' + forcedScheme + ' (UI-only, not a system setting)');\n"
    "    }\n"
    "  } catch (e) { /* never break the page */ }\n"
    "})();\n"
)


def _media_preference_script(scheme):
    return (MEDIA_PREFERENCE_TEMPLATE.replace('__SCHEME_JSON__', json.dumps(scheme))
            .encode('utf-8'))


def _inject_media_preference(html, scheme):
    """Insert exactly one isolated head <script> element before any upstream
    bundle/module runs. Operates on the served bytes only; the files on disk are
    untouched. If no <head> can be found the script is simply prepended."""
    script = b'<script>\n' + _media_preference_script(scheme) + b'</script>'
    head_at = html.lower().find(b'<head')
    if head_at != -1:
        tag_end = html.find(b'>', head_at)
        pos = (tag_end + 1) if tag_end != -1 else head_at + len(b'<head')
    else:
        pos = 0
    return html[:pos] + script + html[pos:]


# --- reference side -----------------------------------------------------------

class ReferenceMatrixHandler(ui_reference_server.Handler):
    """Reference side: unchanged read-only upstream behaviour (routes, assets,
    env.js, POST disabled, /__fixture_stop) plus the guest-config switches and
    the optional media overlay on HTML responses only."""

    def do_GET(self):
        path = urlsplit(self.path).path
        if path == '/api/v1/guest/comm/config':
            return self.json({'code': 0, 'message': 'success',
                              'data': _guest_config_overlay(self.server)})
        return super().do_GET()

    def respond(self, body, content_type, status=200):
        scheme = getattr(self.server, 'color_scheme', None)
        if scheme is not None and content_type == 'text/html; charset=utf-8' and body:
            body = _inject_media_preference(body, scheme)
        return super().respond(body, content_type, status)


# --- candidate side -----------------------------------------------------------

class CandidateMatrixHandler(ui_account_fixture.Handler):
    """Candidate side: 7Board account mock (inherited, stats untouched) plus
    read-only serving of frontends/user/dist/index.html and dist/assets files.
    Static access is restricted to those two path spaces: URL-decoded paths are
    strictly resolved inside the dist tree, symlinks are rejected, directories
    are never listed and only JS/CSS/HTML content types are served."""

    def do_GET(self):
        path = urlsplit(self.path).path
        try:
            if path == '/api/v1/guest/comm/config':
                self.server.bump('requests', 'GET /api/v1/guest/comm/config')
                self._success('success', _guest_config_overlay(self.server))
                return
            body, mime = self._resolve_dist_file(path)
            if body is not None:
                self._respond_file(body, mime)
                return
        except Exception:
            self._internal_error()
            return
        # Passport paths, /__fixture_stats, /__fixture_stop and 404s all keep
        # the inherited fixture behaviour.
        super().do_GET()

    def _resolve_dist_file(self, path):
        """Return (bytes, mime) for an allowed dist file, else (None, None)."""
        try:
            if path in ('/', '/index.html'):
                candidate = DIST_INDEX  # fixed names; no user input involved
            elif path.startswith('/assets/'):
                candidate = DIST_ASSETS / unquote(path[len('/assets/'):])
            else:
                return None, None  # outside the two allowed path spaces
            suffix = candidate.suffix.lower()
            if suffix not in STATIC_MIME:
                return None, None  # JS/CSS/HTML only
            root_real = os.path.normcase(os.path.realpath(str(DIST_ROOT)))
            real = os.path.realpath(str(candidate))
            if os.path.normcase(real) != os.path.normcase(os.path.abspath(str(candidate))):
                return None, None  # a symlink is somewhere in the path: rejected
            rr = os.path.normcase(real)
            if rr != root_real and not rr.startswith(root_real + os.sep):
                return None, None  # escaped the dist tree
            if path.startswith('/assets/'):
                assets_real = os.path.normcase(os.path.realpath(str(DIST_ASSETS)))
                if rr != assets_real and not rr.startswith(assets_real + os.sep):
                    return None, None  # escaped the assets dir (e.g. ..)
            if not os.path.isfile(real):
                return None, None  # missing, or a directory (never listed)
            with open(real, 'rb') as fh:
                return fh.read(), STATIC_MIME[suffix]
        except (OSError, ValueError):
            return None, None  # bounded: any anomaly simply falls through to 404

    def _respond_file(self, body, mime, status=200):
        scheme = getattr(self.server, 'color_scheme', None)
        if scheme is not None and mime == 'text/html; charset=utf-8' and body:
            body = _inject_media_preference(body, scheme)
        self.send_response(status)
        self.send_header('Content-Type', mime)
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Cache-Control', 'no-store')
        self.send_header('X-Content-Type-Options', 'nosniff')
        self.send_header('Content-Security-Policy', CSP)
        self.end_headers()
        try:
            self.wfile.write(body)
        except (ConnectionError, OSError):
            pass  # client went away; nothing else to do


# --- entry point ---------------------------------------------------------------

def main():
    parser = argparse.ArgumentParser(
        description='7Board UI matrix loopback fixture: reference vs candidate '
                    'visuals with matrix switches and an optional isolated '
                    'media-preference overlay (acceptance, read-only, 127.0.0.1)')
    parser.add_argument('--side', required=True, choices=('reference', 'candidate'),
                        help='reference = unmodified upstream fixture; candidate = '
                             'built frontends/user/dist plus the account mock')
    parser.add_argument('--port', type=int, default=0,
                        help='TCP port on 127.0.0.1 (default 0 = ephemeral)')
    parser.add_argument('--color-scheme', choices=('light', 'dark'), default=None,
                        help='force standalone (prefers-color-scheme: light|dark) '
                             'queries via one isolated head script; compound and '
                             'negated media queries are left to the original '
                             'matchMedia (default: media queries untouched)')
    parser.add_argument('--email-verify', action='store_true',
                        help='guest config is_email_verify = 1')
    parser.add_argument('--invite-force', action='store_true',
                        help='guest config is_invite_force = 1')
    parser.add_argument('--suffixes', nargs='?', const='example.test,alt.example.test',
                        default=None, metavar='SUFFIX[,SUFFIX]',
                        help='enable guest config email_whitelist_suffix; only the '
                             'fictional domains example.test / alt.example.test are '
                             'accepted, never an arbitrary network address')
    parser.add_argument('--terms', action='store_true',
                        help='guest config tos_url = /fixture-terms')
    args = parser.parse_args()
    suffixes = _normalize_suffixes(args.suffixes, parser)

    if args.side == 'reference':
        server = http.server.ThreadingHTTPServer(
            ('127.0.0.1', args.port), ReferenceMatrixHandler)
    else:
        server = ui_account_fixture.FixtureServer(('127.0.0.1', args.port))
        # FixtureServer hard-codes its own Handler; swap in our candidate handler
        # at instance level so the real stats machinery stays in service.
        server.RequestHandlerClass = CandidateMatrixHandler
    server.terms_enabled = args.terms
    server.email_verify_enabled = args.email_verify
    server.invite_force_enabled = args.invite_force
    server.suffixes = suffixes
    server.color_scheme = args.color_scheme

    info = {
        'url': 'http://127.0.0.1:%d' % server.server_port,
        'kind': 'ui-matrix-visual-fixture',
        'side': args.side,
        'conditions': {
            'color_scheme': args.color_scheme,
            'email_verify': args.email_verify,
            'invite_force': args.invite_force,
            'terms': args.terms,
            'suffixes': server.suffixes,
        },
    }
    if args.color_scheme:
        info['note'] = ('isolated override for standalone (prefers-color-scheme: '
                        'light|dark) queries injected into served HTML head before '
                        'any bundle runs; compound/negated media queries and the '
                        'system color scheme stay untouched')
    print(json.dumps(info), flush=True)

    try:
        server.serve_forever()
    finally:
        server.server_close()


if __name__ == '__main__':
    main()
