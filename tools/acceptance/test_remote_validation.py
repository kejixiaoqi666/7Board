import ast
import contextlib
import hashlib
import importlib.util
import io
import json
import pathlib
from pathlib import Path
import tempfile
import unittest
from unittest import mock


HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('e2e_remote_under_test', HERE / 'e2e_remote.py')
e2e = importlib.util.module_from_spec(spec)
spec.loader.exec_module(e2e)


class DatabaseValidationTests(unittest.TestCase):
    database = 'sevenboard_test_local_fixture'

    def assertRejected(self, url, database=None):
        with self.assertRaises(ValueError):
            e2e.validate_database_url(url, database or self.database)

    def test_database_url_must_match_database_name(self):
        self.assertRejected('postgresql://sevenboard:REDACTED@127.0.0.1/other_db')

    def test_database_name_rejects_injection_and_path_tricks(self):
        for name in ('sevenboard_test_x;drop', 'sevenboard_test_x/../other',
                     'sevenboard_test_x?sslmode=disable', 'sevenboard_test_'):
            with self.subTest(name=name):
                with self.assertRaises(ValueError):
                    e2e.validate_database_url('postgresql://sevenboard:REDACTED@127.0.0.1/' + name, name)

    def test_non_loopback_host_is_rejected(self):
        self.assertRejected('postgresql://sevenboard:REDACTED@192.0.2.10/' + self.database)

    def test_non_loopback_ipv6_host_is_rejected(self):
        self.assertRejected('postgresql://sevenboard:REDACTED@[::2]/' + self.database)

    def test_ipv6_loopback_is_allowed(self):
        url = 'postgresql://sevenboard:REDACTED@[::1]/' + self.database
        self.assertEqual(e2e.validate_database_url(url, self.database), url)

    def test_query_and_fragment_are_rejected(self):
        self.assertRejected('postgresql://sevenboard:REDACTED@127.0.0.1/' + self.database + '?sslmode=disable')
        self.assertRejected('postgresql://sevenboard:REDACTED@127.0.0.1/' + self.database + '#unsafe')

    def test_empty_password_is_rejected_without_reflecting_secret(self):
        malicious = 'postgresql://sevenboard:@127.0.0.1/' + self.database
        with self.assertRaises(ValueError) as raised:
            e2e.validate_database_url(malicious, self.database)
        self.assertNotIn('sevenboard', str(raised.exception))
        self.assertNotIn('127.0.0.1', str(raised.exception))

    def test_dsn_user_must_match_docker_psql_user(self):
        self.assertRejected('postgresql://other:REDACTED@127.0.0.1/' + self.database)

    def test_missing_url_and_keyword_dsn_are_rejected(self):
        for url in (None, '', 'host=127.0.0.1 dbname=' + self.database,
                    'postgresql://sevenboard:REDACTED@127.0.0.1/sevenboard_test_other'):
            with self.subTest(kind=type(url).__name__):
                self.assertRejected(url)

    def test_parse_errors_do_not_reflect_password(self):
        for suffix in ('?', '#', '?host=192.0.2.1', '#secret'):
            self.assertRejected('postgresql://sevenboard:REDACTED@localhost/' + self.database + suffix)
        for host in ('[not-an-ip]', 'localhost:secret-port', 'localhost:99999'):
            with self.subTest(host=host):
                with self.assertRaises(ValueError) as raised:
                    e2e.validate_database_url('postgresql://sevenboard:REDACTED@' + host + '/' + self.database, self.database)
                self.assertNotIn('sensitive-marker', str(raised.exception))
                self.assertNotIn(host, str(raised.exception))

    def test_whitespace_encoded_database_and_long_names_are_rejected(self):
        self.assertRejected('postgresql://sevenboard:REDACTED@local\nhost/' + self.database)
        self.assertRejected('postgresql://sevenboard:REDACTED@localhost/sevenboard_test_%6cocal_fixture')
        self.assertRejected('postgresql://sevenboard:REDACTED@localhost/' + 'sevenboard_test_' + 'x' * 64,
                            'sevenboard_test_' + 'x' * 64)

    def test_identity_check_uses_existing_sql_path(self):
        url = 'postgresql://sevenboard:REDACTED@localhost/' + self.database
        with mock.patch.object(e2e, 'sql', return_value=[[self.database, 'sevenboard']]) as sql:
            e2e.validate_database_identity(self.database, url)
            sql.assert_called_once_with(self.database, 'SELECT current_database(), current_user;', fetch=True)
        for rows in ([['production', 'sevenboard']], [[self.database, 'other']], [],
                     [[self.database, 'sevenboard'], [self.database, 'sevenboard']]):
            with mock.patch.object(e2e, 'sql', return_value=rows):
                with self.assertRaises(ValueError):
                    e2e.validate_database_identity(self.database, url)

    def test_non_linux_e2e_failure_has_json_and_nonzero_exit(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / 'result.json'
            argv = ['e2e_remote.py', '--panel', 'unused', '--node', 'unused', '--client', 'unused',
                    '--database', self.database, '--output', str(output)]
            with mock.patch.object(e2e.sys, 'argv', argv), mock.patch.object(e2e.platform, 'system', return_value='Windows'), \
                    mock.patch.object(e2e, 'sql') as sql, mock.patch.object(e2e.subprocess, 'run') as run, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(e2e.main(), 1)
                self.assertEqual(json.loads(output.read_text())['status'], 'FAIL')
                sql.assert_not_called()
                run.assert_not_called()


class RunnerSourceTests(unittest.TestCase):
    def test_e2e_snapshot_hash_and_upload_paths_are_frozen(self):
        # Execute only the freeze/hash AST slice, never runner imports, credentials or SSH.
        runner = HERE.parents[1] / '.Codex/project-ops/run-linux-e2e.py'
        tree = ast.parse(runner.read_text(encoding='utf-8'))
        start = next(i for i, n in enumerate(tree.body) if isinstance(n, ast.Assign)
                     and any(isinstance(t, ast.Name) and t.id == 'snapshot' for t in n.targets))
        end = next(i for i, n in enumerate(tree.body) if isinstance(n, ast.Assign)
                   and any(isinstance(t, ast.Name) and t.id == 'digests' for t in n.targets))
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / 'input'
            source.write_bytes(b'frozen input')
            namespace = dict(files={'input': source}, tempfile=tempfile, pathlib=pathlib,
                             hashlib=hashlib, atexit=mock.Mock())
            exec(compile(ast.Module(body=tree.body[start:end + 1], type_ignores=[]), str(runner), 'exec'), namespace)
            try:
                source.write_bytes(b'changed after freeze')
                self.assertNotEqual(namespace['files']['input'], source)
                self.assertEqual(namespace['files']['input'].read_bytes(), b'frozen input')
                self.assertEqual(namespace['digests']['input'], hashlib.sha256(b'frozen input').hexdigest())
            finally:
                namespace['snapshot'].cleanup()

    def test_wrappers_compile_without_assertions(self):
        for name in ('run-linux-e2e.py', 'run-linux-v2bx.py'):
            runner = HERE.parents[1] / '.Codex/project-ops' / name
            tree = ast.parse(runner.read_text(encoding='utf-8'))
            value = next(n.value.value for n in tree.body if isinstance(n, ast.Assign)
                         and any(isinstance(t, ast.Name) and t.id == 'wrapper' for t in n.targets))
            self.assertFalse(any(isinstance(n, ast.Assert) for n in ast.walk(tree)))
            wrapper = ast.parse(value)
            self.assertFalse(any(isinstance(n, ast.Assert) for n in ast.walk(wrapper)))
            compile(wrapper, name + ':wrapper', 'exec')


if __name__ == '__main__':
    unittest.main()
