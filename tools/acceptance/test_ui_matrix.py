"""Local regression tests for the public UI acceptance fixtures."""
import http.client
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import patch

import ui_account_fixture as account
import ui_matrix_server as matrix
import ui_reference_server as reference


class MatrixTests(unittest.TestCase):
    def test_media_query_semantics(self):
        runner = r"""
const vm = require('node:vm'), assert = require('node:assert/strict');
let input = ''; process.stdin.on('data', x => input += x);
process.stdin.on('end', () => {
  for (const [scheme, script] of Object.entries(JSON.parse(input))) {
    const seen = [], original = { marker: 'native', matches: false };
    const window = { console: { info() {} }, matchMedia(q) { assert.equal(this, window); seen.push(q); return original; } };
    vm.runInNewContext(script, { window });
    assert.equal(window.matchMedia('(prefers-color-scheme: dark)').matches, scheme === 'dark');
    assert.equal(window.matchMedia(' ( PREFERS-COLOR-SCHEME : LIGHT ) ').matches, scheme === 'light');
    for (const q of ['not (prefers-color-scheme: dark)', '(prefers-color-scheme: dark) and (min-width: 999999px)', 'screen and (prefers-color-scheme: light)', '(pointer: coarse)', '(prefers-color-scheme: no-preference)']) {
      assert.equal(window.matchMedia(q), original); assert.equal(seen.at(-1), q);
    }
  }
  console.log('standalone media overrides and native delegation verified');
});
"""
        payload = {scheme: matrix._media_preference_script(scheme).decode() for scheme in ['light', 'dark']}
        result = subprocess.run(['node', '-e', runner], input=json.dumps(payload), text=True, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_script_precedes_bundle_without_touching_html_input(self):
        original = b'<html><head><script type="module" src="/assets/x.js"></script></head><body></body></html>'
        result = matrix._inject_media_preference(original, 'light')
        self.assertEqual(result.count(b'<script>'), 1)
        self.assertLess(result.index(b'<script>'), result.index(b'type="module"'))
        self.assertIn(b'</script><script type="module"', result)
        self.assertNotIn(b'__7Board', original)

    def test_reference_path_boundaries(self):
        with tempfile.TemporaryDirectory(prefix='7board-reference-boundary-') as temp:
            base = Path(temp); root = base / 'root'; root.mkdir()
            (root / 'index.html').write_bytes(b'fixture index')
            (base / 'outside.html').write_bytes(b'outside fixture marker')
            with patch.object(reference, 'REFERENCE', root):
                self.assertEqual(reference._read_reference_file('index.html'), b'fixture index')
                for path in ['../outside.html', '.', 'missing.html', 'bad\x00.html']:
                    self.assertIsNone(reference._read_reference_file(path))

    def test_reference_rejects_real_linked_directory(self):
        with tempfile.TemporaryDirectory(prefix='7board-reference-link-') as temp:
            base = Path(temp); root = base / 'root'; root.mkdir(); outside = base / 'outside'; outside.mkdir()
            (outside / 'x.js').write_bytes(b'outside fixture marker')
            link = root / 'assets'
            if os.name == 'nt':
                result = subprocess.run(['cmd.exe', '/c', 'mklink', '/J', str(link), str(outside)], capture_output=True, timeout=5)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            else:
                link.symlink_to(outside, target_is_directory=True)
            try:
                with patch.object(reference, 'REFERENCE', root):
                    self.assertIsNone(reference._read_reference_file('assets/x.js'))
            finally:
                if os.name == 'nt': os.rmdir(link)
                else: link.unlink()

    def test_reference_stop_survives_write_failure(self):
        stopped = threading.Event()
        handler = object.__new__(reference.Handler)
        handler.path = '/__fixture_stop'
        handler.server = type('Server', (), {'shutdown': lambda self: stopped.set()})()
        def broken(_value): raise BrokenPipeError('fixture disconnect')
        handler.json = broken
        with self.assertRaises(BrokenPipeError): handler.do_POST()
        self.assertTrue(stopped.wait(1), 'shutdown was not dispatched')

    def test_candidate_static_boundaries_and_links(self):
        with tempfile.TemporaryDirectory(prefix='7board-candidate-boundary-') as temp:
            base = Path(temp); root = base / 'dist'; assets = root / 'assets'; assets.mkdir(parents=True)
            (root / 'index.html').write_bytes(b'fixture index'); (assets / 'x.js').write_bytes(b'fixture js')
            (base / 'outside.js').write_bytes(b'outside fixture marker')
            handler = object.__new__(matrix.CandidateMatrixHandler)
            with patch.object(matrix, 'DIST_ROOT', root), patch.object(matrix, 'DIST_INDEX', root / 'index.html'), patch.object(matrix, 'DIST_ASSETS', assets):
                self.assertEqual(handler._resolve_dist_file('/')[0], b'fixture index')
                self.assertEqual(handler._resolve_dist_file('/assets/x.js')[0], b'fixture js')
                for path in ['/assets/%2e%2e/index.html', '/assets/%2e%2e/%2e%2e/outside.js', '/assets/', '/assets/%00.js', '/package.json']:
                    self.assertEqual(handler._resolve_dist_file(path), (None, None), path)

    def test_http_envelopes_conditions_stats_and_stop(self):
        for side in ['reference', 'candidate']:
            with self.subTest(side=side):
                if side == 'reference':
                    server = reference.ThreadingHTTPServer(('127.0.0.1', 0), matrix.ReferenceMatrixHandler)
                else:
                    server = account.FixtureServer(('127.0.0.1', 0)); server.RequestHandlerClass = matrix.CandidateMatrixHandler
                server.color_scheme = 'light'; server.terms_enabled = True
                server.email_verify_enabled = True; server.invite_force_enabled = True; server.suffixes = list(matrix.ALLOWED_SUFFIXES)
                thread = threading.Thread(target=server.serve_forever, daemon=True); thread.start()
                def request(method, path, body=None):
                    connection = http.client.HTTPConnection('127.0.0.1', server.server_port, timeout=3)
                    try:
                        connection.request(method, path, body=body)
                        result = connection.getresponse(); return result.status, result.read()
                    finally: connection.close()
                try:
                    status, html = request('GET', '/')
                    self.assertEqual(status, 200)
                    self.assertIn(b'<script>\n/* 7Board', html)
                    status, body = request('GET', '/api/v1/guest/comm/config'); config = json.loads(body)
                    self.assertEqual(status, 200)
                    self.assertEqual(config['data']['email_whitelist_suffix'], list(matrix.ALLOWED_SUFFIXES))
                    self.assertEqual(config['data']['tos_url'], '/fixture-terms')
                    self.assertEqual(config['data']['is_email_verify'], 1)
                    self.assertEqual(config['data']['is_invite_force'], 1)
                    if side == 'candidate':
                        self.assertEqual(config['status'], 'success')
                        _, stats = request('GET', '/__fixture_stats')
                        self.assertEqual(json.loads(stats)['requests']['GET /api/v1/guest/comm/config'], 1)
                    else:
                        self.assertEqual(config['code'], 0)
                        self.assertEqual(request('POST', '/api/v1/passport/auth/register', b'{}')[0], 405)
                    self.assertEqual(request('POST', '/__fixture_stop', b'')[0], 200)
                    thread.join(2); self.assertFalse(thread.is_alive())
                finally:
                    if thread.is_alive(): server.shutdown(); thread.join(2)
                    server.server_close()


if __name__ == '__main__':
    unittest.main(verbosity=2)
