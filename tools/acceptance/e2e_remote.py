"""Linux end-to-end gate: real 7Board + PostgreSQL + production 7Node fleet + official sing-box.

Runs only against a disposable database and loopback listeners. The caller supplies the
locally built binaries; nothing is compiled here.  Standard library only.
"""
import argparse, hashlib, json, os, platform, re, signal, socket, struct, subprocess, sys, tempfile, threading, time
import http.client as httpclient
from pathlib import Path
from urllib.parse import urlsplit, urlunsplit

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import protocols as P  # copied from xboard-node-rust/scripts/test_native_protocols.py

USER_UUID = P.USER
TOKEN = 'e2e-loopback-fixture-token'
CONTAINER = '7board-postgres-candidate'


def fail(message):
    raise ValueError(message)


def require(condition, message):
    if not condition:
        fail(message)


def validate_database_name(database):
    require(isinstance(database, str) and len(database) <= 63
            and re.fullmatch(r'sevenboard_test_[a-z0-9_]+', database) is not None,
            'invalid disposable database name')
    return database


def validate_database_url(database, database_name):
    validate_database_name(database_name)
    require(isinstance(database, str) and database, 'missing SEVENBOARD_TEST_DATABASE_URL')
    require(not any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in database),
            'database URL must not contain raw whitespace or control characters')
    try:
        parsed = urlsplit(database)
        host, port = parsed.hostname, parsed.port
    except ValueError:
        raise ValueError('invalid database URL') from None
    require(parsed.scheme in ('postgres', 'postgresql'), 'database URL must use PostgreSQL scheme')
    require(host in ('127.0.0.1', 'localhost', '::1'), 'database URL must target loopback')
    require(port is None or 1 <= port <= 65535, 'invalid database URL port')
    require('?' not in database and '#' not in database, 'database URL must not contain query or fragment')
    require(parsed.path == '/' + database_name, 'database URL database must match --database')
    require(parsed.username == 'sevenboard', 'database URL user must match docker psql user')
    require(parsed.password not in (None, ''), 'database URL must include a non-empty password')
    return urlunsplit((parsed.scheme, parsed.netloc, parsed.path, '', ''))


def validate_database_identity(database, database_url):
    parsed = urlsplit(database_url)
    rows = sql(database, 'SELECT current_database(), current_user;', fetch=True)
    require(rows == [[database, parsed.username]], 'database identity mismatch')


def sh(*args, input=None, timeout=60):
    return subprocess.run(args, input=input, text=True, capture_output=True, timeout=timeout)


def sql(database, text, fetch=False):
    result = sh('docker', 'exec', '-i', '-e', 'PGOPTIONS=-csevenboard.tenant_id=00000000-0000-0000-0000-000000000001',
                CONTAINER, 'psql', '-X', '-U', 'sevenboard', '-d', database,
                '-v', 'ON_ERROR_STOP=1', '-At', '-F', '|', input=text)
    if result.returncode:
        raise RuntimeError('sql failed: ' + result.stderr[-600:])
    return [line.split('|') for line in result.stdout.splitlines() if line] if fetch else None


def http(port, method, path, body=None):
    connection = httpclient.HTTPConnection('127.0.0.1', port, timeout=15)
    connection.request(method, path, json.dumps(body) if body is not None else None,
                       {'Content-Type': 'application/json'})
    response = connection.getresponse()
    data = response.read()
    connection.close()
    try:
        return response.status, json.loads(data)
    except ValueError:
        return response.status, data[:200]


def hwm(pid):
    try:
        for line in Path(f'/proc/{pid}/status').read_text().splitlines():
            if line.startswith('VmHWM:'):
                return int(line.split()[1]) // 1024
    except OSError:
        return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--panel', type=Path, required=True)
    ap.add_argument('--node', type=Path, required=True)
    ap.add_argument('--client', type=Path, required=True)
    ap.add_argument('--database', required=True)
    ap.add_argument('--output', type=Path, required=True)
    args = ap.parse_args()
    result = {'observed_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()), 'checks': {}, 'cases': []}
    try:
        require(platform.system() == 'Linux', 'e2e remote fixture must run on Linux')
        args.database_url = validate_database_url(os.environ.get('SEVENBOARD_TEST_DATABASE_URL'), args.database)
        validate_database_identity(args.database, args.database_url)
    except Exception as error:
        result.update(status='FAIL', error_type=type(error).__name__)
        args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return 1
    keep = []
    with tempfile.TemporaryDirectory(prefix='7board-e2e-') as temp:
        directory = Path(temp); directory.chmod(0o700)
        cert, key = directory / 'cert.pem', directory / 'key.pem'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-subj', '/CN=localhost',
                        '-addext', 'subjectAltName=DNS:localhost', '-keyout', str(key), '-out', str(cert)],
                       check=True, capture_output=True)
        key.chmod(0o600)
        panel_port = P.port()
        env = dict(os.environ, SEVENBOARD_DATABASE_URL=args.database_url, SEVENBOARD_DB_MIGRATE='true',
                   SEVENBOARD_BIND=f'127.0.0.1:{panel_port}', SEVENBOARD_BUILD_ID='e2e-20261008',
                   SEVENBOARD_DB_MAX_CONNECTIONS='8')
        panel = subprocess.Popen([str(args.panel)], env=env, stdout=(directory / 'panel.log').open('wb'), stderr=subprocess.STDOUT)
        keep.append(panel)
        try:
            P.wait(lambda: http(panel_port, 'GET', '/readyz')[0] == 200, 30)
            status, body = http(panel_port, 'GET', '/readyz')
            result['checks']['readyz'] = {'http': status, 'schema_version': body.get('schema_version')}
            require(body.get('schema_version') == 11, 'unexpected schema version')
            reality = {'server': {}, 'client': {}}
            cases = [c for c in P.matrix(cert, key, reality) if c['label'] != 'vision-reality-xudp']
            digest = hashlib.sha256(TOKEN.encode()).hexdigest()
            statements = [f"INSERT INTO users(id,email,email_normalized,password_hash,compat_user_id) VALUES('{USER_UUID}','e2e@example.invalid','e2e@example.invalid','fixture-not-a-password',7);",
                          f"INSERT INTO node_user_credentials(user_id,credential_uuid) VALUES('{USER_UUID}','{USER_UUID}') ON CONFLICT DO NOTHING;"]
            for case in cases:
                node = dict(case['node'])
                number = node.pop('node_id'); protocol = node.pop('protocol'); node.pop('base_config', None)
                if 'obfs-password' in node:
                    node['obfs_password'] = node.pop('obfs-password')
                policy = json.dumps(node)
                logical = '00000000-0000-4000-9000-%012d' % number
                member = '00000000-0000-4000-a000-%012d' % number
                statements.append(
                    f"INSERT INTO logical_nodes(id,name,node_kind,compat_node_id,protocol_policy) VALUES('{logical}','{case['label']}','{protocol}',{number},$j${policy}$j$::jsonb);"
                    f"INSERT INTO node_members(id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status,compat_machine_id,traffic_mode) "
                    f"VALUES('{member}','{logical}','m{number}','127.0.0.1',{node['server_port']},decode('{digest}','hex'),'pending',1,'batch_v1');")
            sql(args.database, '\n'.join(statements))
            first_number = cases[0]['node']['node_id']
            auth_query = f'?token={TOKEN}&node_id={first_number}&machine_id=1'
            sql(args.database, f"INSERT INTO plans(id,slug,name,interval_days,speed_limit_bps) VALUES('00000000-0000-4000-8000-000000000001','speed-contract','speed',30,10000000);"
                f"INSERT INTO subscriptions(id,user_id,plan_id,status,starts_at,ends_at) VALUES('00000000-0000-4000-8000-000000000002','{USER_UUID}','00000000-0000-4000-8000-000000000001','active',now()-interval '1 hour',now()+interval '1 hour');")
            wire_status, wire_users = http(panel_port, 'GET', '/api/v1/server/UniProxy/user' + auth_query)
            result['checks']['speed_limit_contract'] = wire_status == 200 and wire_users['users'][0]['speed_limit'] == 80
            sql(args.database, "DELETE FROM subscriptions; DELETE FROM plans;")
            nodes = {c['node']['node_id']: c for c in cases}
            tcp, udp = P.TcpEcho(('127.0.0.1', 0), P.Echo), P.UdpEcho(('127.0.0.1', 0), P.DatagramEcho)
            for server in (tcp, udp):
                threading.Thread(target=server.serve_forever, daemon=True).start()
            runtimes = [{'panel_url': f'http://127.0.0.1:{panel_port}', 'allow_loopback_http': True, 'token_env': 'E2E_TOKEN',
                         'node_id': n, 'machine_id': 1, 'state_dir': str(directory / f'node-{n}'), 'embedded': True,
                         'websocket': False, 'poll_seconds': 30, 'report_seconds': 1, 'traffic_reporting': True,
                         'sevenboard_traffic_batches': True, 'traffic_checkpoint_ms': 100} for n in nodes]
            config = directory / 'fleet.json'
            config.write_text(json.dumps({'version': 1, 'nodes': runtimes}))
            runtime_env = dict(os.environ, E2E_TOKEN=TOKEN)
            subprocess.run([str(args.node), '--config', str(config), '--check'], env=runtime_env, check=True, capture_output=True, timeout=30)

            def start():
                process = subprocess.Popen([str(args.node), '--config', str(config)], env=runtime_env,
                                           stdout=(directory / 'runtime.log').open('ab'), stderr=subprocess.STDOUT)
                keep.append(process)
                return process

            def stop(process):
                process.send_signal(signal.SIGTERM)
                process.wait(timeout=30)
                require(process.returncode == 0, 'graceful stop failed')

            def drive(number, label, payload=True):
                with P.official(args.client, nodes[number]['outbound'], directory, label) as socks_port:
                    stream, _ = P.socks(1, socks_port, tcp.server_address)
                    with stream:
                        stream.sendall(P.TCP_PAYLOAD if payload else b'x' * 1000)
                        require(P.receive(stream, len(P.TCP_PAYLOAD) if payload else 1000), 'TCP payload was not received')
                    if payload:
                        association, endpoint = P.socks(3, socks_port, ('0.0.0.0', 0))
                        with association, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as datagram:
                            datagram.settimeout(12)
                            frame = b'\0\0\0\1' + socket.inet_aton('127.0.0.1') + struct.pack('!H', udp.server_address[1]) + P.UDP_PAYLOAD
                            datagram.sendto(frame, endpoint)
                            returned = datagram.recv(65536)
                            require(returned[10:] == P.UDP_PAYLOAD, 'UDP payload mismatch')

            def totals():
                rows = sql(args.database, "SELECT n.compat_node_id, count(*), sum(b.total_up), sum(b.total_down) FROM traffic_batches b "
                           "JOIN node_members m ON m.id=b.node_member_id JOIN logical_nodes n ON n.id=m.logical_node_id GROUP BY 1 ORDER BY 1", True)
                return {int(r[0]): (int(r[1]), int(r[2]), int(r[3])) for r in rows}

            runtime = start()
            first = next(iter(nodes))
            for number, case in nodes.items():
                P.wait(lambda: runtime.poll() is None and bool(list((directory / f'node-{number}').glob('*.sock'))), 40)
                try:
                    drive(number, case['label'])
                    result['cases'].append({'node_id': number, 'case': case['label'], 'wire': 'PASS'})
                except BaseException as error:
                    result['cases'].append({'node_id': number, 'case': case['label'], 'wire': 'FAIL', 'error': type(error).__name__ + ': ' + str(error)[:300]})
            def drained():
                for number in nodes:
                    path = directory / f'node-{number}/traffic.json'
                    if not path.exists():
                        return False
                    book = json.loads(path.read_text())
                    if book.get('flight') is not None or book.get('pending') or book.get('rejected'):
                        return False
                return True
            time.sleep(3)  # let the final collection checkpoint reach the outbox before draining
            P.wait(drained, 45)
            result['rss_mb'] = {'sevenboard': hwm(panel.pid), 'node_fleet': hwm(runtime.pid)}
            stop(runtime)
            passed = [c['node_id'] for c in result['cases'] if c['wire'] == 'PASS']
            counted = totals()
            missing = [n for n in passed if counted.get(n, (0, 0, 0))[1:] != (69000, 69000)]
            diagnostics = {}
            for n in missing:
                state = directory / f'node-{n}'
                try:
                    book = json.loads((state / 'traffic.json').read_text())
                    native = json.loads((state / 'native-traffic.json').read_text())
                    diagnostics[str(n)] = {'pending': book.get('pending'), 'flight': book.get('flight'),
                                           'mode': book.get('report_mode'), 'native_counters': native.get('counters')}
                except (OSError, ValueError) as error:
                    diagnostics[str(n)] = {'error': type(error).__name__}
            result['checks']['missing_node_diagnostics'] = diagnostics
            result['accounting'] = {str(n): list(counted.get(n, (0, 0, 0))) for n in passed}
            result['checks']['exact_per_node_bytes'] = all(counted.get(n, (0, 0, 0))[1:] == (69000, 69000) for n in passed)
            used = int(sql(args.database, "SELECT traffic_used_bytes FROM users WHERE compat_user_id=7", True)[0][0])
            result['checks']['user_used_bytes'] = {'actual': used, 'expected': 138000 * len(passed)}
            result['checks']['legacy_samples'] = int(sql(args.database, 'SELECT count(*) FROM legacy_traffic_samples', True)[0][0])
            # Restart: acknowledged batches must not be replayed; the epoch and sequence must continue.
            def batch_ids():
                rows = sql(args.database, "SELECT id,total_up,total_down FROM traffic_batches ORDER BY id", True)
                return {r[0]: (int(r[1]), int(r[2])) for r in rows}
            before = batch_ids(); epoch_before = json.loads((directory / f'node-{first}/traffic.json').read_text())['report_epoch']
            runtime = start(); time.sleep(8)
            current = batch_ids()
            # Acknowledged batches must be byte-identical and no batch may be duplicated by identity.
            result['checks']['restart_no_replay'] = current == before
            result['checks']['restart_new_batches_after_idle'] = len(current) - len(before)
            P.wait(lambda: bool(list((directory / f'node-{first}').glob('*.sock'))), 40)
            restart_before = totals()[first][1:]
            drive(first, nodes[first]['label'] + '-restart', payload=False)
            P.wait(lambda: totals()[first][1:] == tuple(value + 1000 for value in restart_before), 15)
            P.wait(drained, 30)
            stop(runtime)
            after = totals()
            result['checks']['restart_epoch_stable'] = json.loads((directory / f'node-{first}/traffic.json').read_text())['report_epoch'] == epoch_before
            result['checks']['restart_increment'] = list(after[first]) if first in after else None
            result['checks']['restart_new_bytes_exact'] = after[first][1:] == tuple(value + 1000 for value in restart_before)
            # Replay and conflict probes against the real HTTP endpoint using the stored batch identity.
            row = sql(args.database, f"SELECT b.node_epoch,b.id,b.first_sequence,b.total_up,b.total_down FROM traffic_batches b JOIN node_members m ON m.id=b.node_member_id "
                      f"JOIN logical_nodes n ON n.id=m.logical_node_id WHERE n.compat_node_id={first} ORDER BY b.first_sequence DESC LIMIT 1", True)[0]
            request = {'token': TOKEN, 'node_id': first, 'machine_id': 1, 'node_epoch': row[0], 'batch_id': row[1], 'sequence': int(row[2]),
                       'records': [{'user_id': 7, 'bytes_up': int(row[3]), 'bytes_down': int(row[4])}]}
            used_before = sql(args.database, "SELECT traffic_used_bytes FROM users WHERE compat_user_id=7", True)[0][0]
            duplicate = http(panel_port, 'POST', '/api/v2/server/traffic/batches', request)
            conflict = http(panel_port, 'POST', '/api/v2/server/traffic/batches', dict(request, records=[dict(request['records'][0], bytes_up=request['records'][0]['bytes_up'] + 1)]))
            legacy = http(panel_port, 'POST', '/api/v2/server/report', {'token': TOKEN, 'node_id': first, 'machine_id': 1, 'traffic': {'7': [1, 1]}})
            wrong = http(panel_port, 'POST', '/api/v2/server/traffic/batches', dict(request, token='wrong'))
            used_after = sql(args.database, "SELECT traffic_used_bytes FROM users WHERE compat_user_id=7", True)[0][0]
            result['checks']['replay_probe'] = {'duplicate': [duplicate[0], duplicate[1].get('duplicate') if isinstance(duplicate[1], dict) else None],
                                                'conflict': conflict[0], 'legacy_after_switch': [legacy[0], legacy[1].get('error') if isinstance(legacy[1], dict) else None],
                                                'wrong_token': wrong[0], 'bytes_unchanged': used_before == used_after}
            probe = result['checks']['replay_probe']
            require(probe['duplicate'] == [200, True] and probe['conflict'] == 409, 'replay contract mismatch')
            require(probe['legacy_after_switch'] == [422, 'traffic_mode_conflict'], 'legacy mode contract mismatch')
            require(probe['wrong_token'] == 401 and probe['bytes_unchanged'], 'token replay changed bytes')
            require(result['checks']['legacy_samples'] == 0, 'legacy samples were written')

            # The real node must quarantine a confirmed rollback, keep collecting,
            # report later batches, then retry the original identity after repair.
            runtime = start()
            P.wait(lambda: bool(list((directory / f'node-{first}').glob('*.sock'))), 40)
            time.sleep(2)
            sql(args.database, f"UPDATE users SET expires_at=now()-interval '1 hour' WHERE id='{USER_UUID}';")
            drive(first, nodes[first]['label'] + '-rejected', payload=False)
            book_path = directory / f'node-{first}/traffic.json'
            P.wait(lambda: bool(json.loads(book_path.read_text()).get('rejected')), 15)
            rejected_book = json.loads(book_path.read_text())
            rejected_batch = rejected_book['rejected'][0]
            rejected_sequence = rejected_batch['id']
            sql(args.database, f"UPDATE users SET expires_at=NULL WHERE id='{USER_UUID}';")
            before_recovery = totals().get(first, (0, 0, 0))[1:]
            drive(first, nodes[first]['label'] + '-after-rejected', payload=False)
            P.wait(lambda: all(a > b for a, b in zip(totals().get(first, (0, 0, 0))[1:], before_recovery)), 15)
            time.sleep(2)
            stop(runtime)
            single = directory / 'single-node.json'
            single.write_text(json.dumps(next(row for row in runtimes if row['node_id'] == first)))
            completed = subprocess.run([str(args.node), '--config', str(single), '--traffic-retry-rejected', str(rejected_sequence)],
                                       env=runtime_env, capture_output=True, timeout=15)
            require(completed.returncode == 0, 'rejected retry command failed')
            runtime = start()
            P.wait(drained, 30)
            stop(runtime)
            final_book = json.loads(book_path.read_text())
            receipt = sql(args.database, f"SELECT total_up,total_down FROM traffic_batches WHERE node_member_id='00000000-0000-4000-a000-{first:012d}' "
                          f"AND node_epoch='{rejected_book['report_epoch']}' AND first_sequence={rejected_sequence}", True)
            result['checks']['rejected_recovery'] = (bool(receipt)
                and tuple(map(int, receipt[0])) == tuple(rejected_batch['traffic']['7'])
                and not final_book.get('rejected') and final_book['report_epoch'] == rejected_book['report_epoch'])
            result['checks']['old_service_untouched_marker'] = 'script touched only disposable database and loopback ports'
        except Exception as error:
            result['status'] = 'FAIL'
            result['error_type'] = type(error).__name__
        finally:
            for process in keep:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
            for name in ('panel.log', 'runtime.log'):
                path = directory / name
                if path.exists():
                    result['checks'][name + '_tail'] = path.read_text(errors='replace')[-1500:]
    ok = (not result.get('error_type') and len(result['cases']) == 34
          and all(c['wire'] == 'PASS' for c in result['cases']) and result['checks'].get('exact_per_node_bytes')
          and result['checks'].get('user_used_bytes', {}).get('actual') == result['checks'].get('user_used_bytes', {}).get('expected')
          and result['checks'].get('restart_no_replay') and result['checks'].get('restart_epoch_stable')
          and result['checks'].get('speed_limit_contract') and result['checks'].get('rejected_recovery')
          and result['checks'].get('restart_new_bytes_exact'))
    result['status'] = 'PASS' if ok else 'FAIL'
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result['status'] == 'PASS' else 1


if __name__ == '__main__':
    raise SystemExit(main())
