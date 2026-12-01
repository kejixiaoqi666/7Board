"""Pinned official V2bX -> real 7Board/PostgreSQL loopback acceptance."""
import argparse
import hashlib
import http.client
import json
import os
import platform
from pathlib import Path
import signal
import socket
import struct
import subprocess
import tempfile
import threading
import time

import e2e_remote as E
import protocols as P

V2BX_SHA = '8158c79740fcb4b628844bb63cf98ac3c4810c4c81550e6be609538fcc89fb19'
CLIENT_SHA = 'fc9c6e6ab345f045b16a0ed10d1ff28d68e8e56e7749fca30738d1406e98d7b8'
TOKEN = 'v2bx-loopback-fixture-token'


def request(port, method, path, body=None, headers=None):
    connection = http.client.HTTPConnection('127.0.0.1', port, timeout=15)
    payload = None if body is None else json.dumps(body)
    connection.request(method, path, payload, dict({'Content-Type': 'application/json'}, **(headers or {})))
    response = connection.getresponse()
    raw = response.read()
    tag = response.getheader('ETag')
    status = response.status
    connection.close()
    return status, json.loads(raw) if raw else None, tag


def main():
    parser = argparse.ArgumentParser()
    for name in ('panel', 'v2bx', 'client', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--database', required=True)
    args = parser.parse_args()
    if platform.system() != 'Linux':
        raise RuntimeError('v2bx remote fixture must run on Linux')
    E.validate_database_name(args.database)
    if hashlib.sha256(args.v2bx.read_bytes()).hexdigest() != V2BX_SHA:
        raise ValueError('V2bX executable SHA mismatch')
    if hashlib.sha256(args.client.read_bytes()).hexdigest() != CLIENT_SHA:
        raise ValueError('client executable SHA mismatch')
    url = E.validate_database_url(os.environ.get('SEVENBOARD_TEST_DATABASE_URL'), args.database)
    E.validate_database_identity(args.database, url)
    result = {'checks': {}, 'cases': [], 'v2bx_binary_sha256': V2BX_SHA,
              'scope': 'disposable database and loopback only', 'status': 'FAIL'}
    processes = []
    servers = []
    with tempfile.TemporaryDirectory(prefix='7board-v2bx-') as folder:
        directory = Path(folder)
        directory.chmod(0o700)
        cert, key = directory / 'cert.pem', directory / 'key.pem'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost',
                        '-keyout', str(key), '-out', str(cert)], check=True, capture_output=True)
        key.chmod(0o600)
        try:
            port = P.port()
            env = dict(os.environ, SEVENBOARD_DATABASE_URL=url, SEVENBOARD_DB_MIGRATE='true',
                       SEVENBOARD_BIND=f'127.0.0.1:{port}', SEVENBOARD_BUILD_ID='v2bx-acceptance-20261008')
            panel = subprocess.Popen([str(args.panel)], env=env,
                                     stdout=(directory / 'panel.log').open('wb'), stderr=subprocess.STDOUT)
            processes.append(panel)
            P.wait(lambda: request(port, 'GET', '/readyz')[0] == 200, 30)
            labels = {'vless', 'vmess', 'trojan', 'shadowsocks', 'anytls', 'hysteria2', 'tuic',
                      'hysteria2-salamander', 'vless-ws', 'vmess-grpc', 'trojan-ws'}
            cases = [case for case in P.matrix(cert, key, {'server': {}, 'client': {}}) if case['label'] in labels]
            E.require(len(cases) == 11, 'unexpected V2bX case count')
            statements = [f"INSERT INTO users(id,email,email_normalized,password_hash,compat_user_id,metadata) VALUES('{P.USER}','v2bx@example.invalid','v2bx@example.invalid','not-a-password',7,'{{\"device_limit\":32}}');",
                          f"INSERT INTO node_user_credentials(user_id,credential_uuid) VALUES('{P.USER}','{P.USER}');"]
            digest = hashlib.sha256(TOKEN.encode()).hexdigest()
            entries = []
            for case in cases:
                policy = dict(case['node'])
                number = policy.pop('node_id')
                kind = policy.pop('protocol')
                policy.pop('base_config', None)
                if 'obfs-password' in policy:
                    policy['obfs_password'] = policy.pop('obfs-password')
                logical = f'00000000-0000-4000-9000-{number:012d}'
                member = f'00000000-0000-4000-a000-{number:012d}'
                statements.append(f"INSERT INTO logical_nodes(id,name,node_kind,compat_node_id,protocol_policy) VALUES('{logical}','{case['label']}','{kind}',{number},$j${json.dumps(policy)}$j$::jsonb);"
                                  f"INSERT INTO node_members(id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status,traffic_mode) VALUES('{member}','{logical}','fixture-{number}','127.0.0.1',{policy['server_port']},decode('{digest}','hex'),'pending','legacy');")
                entries.append({'Core': 'sing', 'ApiHost': f'http://127.0.0.1:{port}', 'ApiKey': TOKEN,
                                'NodeID': number, 'NodeType': kind, 'Timeout': 10, 'ListenIP': '127.0.0.1',
                                'SendIP': '127.0.0.1', 'DeviceOnlineMinTraffic': 0, 'ReportMinTraffic': 0,
                                'EnableSniff': False, 'CertConfig': {'CertMode': 'file', 'CertDomain': 'localhost',
                                'CertFile': str(cert), 'KeyFile': str(key)}})
            E.sql(args.database, '\n'.join(statements))
            query = f'?token={TOKEN}&node_id=1&node_type=V2RAY'
            for endpoint in ('config', 'user'):
                path = '/api/v1/server/UniProxy/' + endpoint + query
                status, body, etag = request(port, 'GET', path, headers={'X-Response-Format': 'msgpack'})
                E.require(status == 200 and isinstance(body, dict) and etag, 'V2bX response contract mismatch')
                E.require(request(port, 'GET', path, headers={'If-None-Match': etag})[0] == 304, 'ETag contract mismatch')
            E.require(request(port, 'GET', '/api/v1/server/UniProxy/alivelist' + query)[1] == {'alive': {}}, 'initial alive contract mismatch')
            E.require(request(port, 'POST', '/api/v1/server/UniProxy/alive' + query, {'7': ['192.0.2.1', '192.0.2.1:42']})[0] == 200, 'alive update failed')
            E.require(request(port, 'GET', '/api/v1/server/UniProxy/alivelist' + query)[1] == {'alive': {'7': 1}}, 'alive list contract mismatch')
            status = {'cpu': 20, 'mem': {'total': 1000, 'used': 200},
                      'swap': {'total': 0, 'used': 0}, 'disk': {'total': 1000, 'used': 100}}
            E.require(request(port, 'POST', '/api/v1/server/UniProxy/status' + query, status)[0] == 200, 'status update failed')
            E.require(request(port, 'GET', '/api/v1/server/UniProxy/alivelist' + query)[1] == {'alive': {'7': 1}}, 'alive list contract mismatch')
            E.require(request(port, 'GET', '/api/v1/server/UniProxy/config?token=wrong&node_id=1')[0] == 401, 'wrong token was accepted')
            result['checks']['http_contract'] = True
            tcp = P.TcpEcho(('127.0.0.1', 0), P.Echo)
            udp = P.UdpEcho(('127.0.0.1', 0), P.DatagramEcho)
            servers.extend([tcp, udp])
            for server in servers:
                threading.Thread(target=server.serve_forever, daemon=True).start()
            config = directory / 'v2bx.json'
            config.write_text(json.dumps({'Log': {'Level': 'info'}, 'Cores': [{'Type': 'sing',
                                         'Log': {'Level': 'error'}, 'NTP': {'Enable': False}}], 'Nodes': entries}))
            runtime = subprocess.Popen([str(args.v2bx), 'server', '-c', str(config), '--watch=false'],
                                       cwd=directory, stdout=(directory / 'v2bx.log').open('wb'), stderr=subprocess.STDOUT)
            processes.append(runtime)
            P.wait(lambda: 'Nodes started' in (directory / 'v2bx.log').read_text(errors='replace'), 40)
            for case in cases:
                try:
                    with P.official(args.client, case['outbound'], directory, 'v2bx-' + case['label']) as socks_port:
                        stream, _ = P.socks(1, socks_port, tcp.server_address)
                        with stream:
                            stream.sendall(P.TCP_PAYLOAD)
                            E.require(P.receive(stream, len(P.TCP_PAYLOAD)) == P.TCP_PAYLOAD, 'TCP payload mismatch')
                        association, endpoint = P.socks(3, socks_port, ('0.0.0.0', 0))
                        with association, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as datagram:
                            datagram.settimeout(12)
                            frame = b'\0\0\0\1' + socket.inet_aton('127.0.0.1') + struct.pack('!H', udp.server_address[1]) + P.UDP_PAYLOAD
                            datagram.sendto(frame, endpoint)
                            E.require(datagram.recv(65536)[10:] == P.UDP_PAYLOAD, 'UDP payload mismatch')
                    result['cases'].append({'case': case['label'], 'node_id': case['node']['node_id'], 'wire': 'PASS'})
                except Exception as error:
                    result['cases'].append({'case': case['label'], 'node_id': case['node']['node_id'],
                                            'wire': 'FAIL', 'error_type': type(error).__name__})
            def traffic():
                rows = E.sql(args.database, 'SELECT n.compat_node_id,sum(s.bytes_up),sum(s.bytes_down) FROM legacy_traffic_samples s JOIN logical_nodes n ON n.id=s.logical_node_id GROUP BY 1', True)
                return {int(r[0]): [int(r[1]), int(r[2])] for r in rows}
            P.wait(lambda: len(traffic()) == len(cases), 90)
            accounted = traffic()
            result['checks']['accounting'] = accounted
            expected = [69000, 69000]
            actual = {str(c['node']['node_id']): accounted.get(c['node']['node_id'], [0, 0]) for c in cases}
            result['checks']['all_nodes_metered'] = all(actual[str(c['node']['node_id'])] == expected for c in cases)
            result['checks']['all_nodes_metered_expected'] = expected
            result['checks']['all_nodes_metered_actual'] = actual
            used = int(E.sql(args.database, "SELECT traffic_used_bytes FROM users WHERE compat_user_id=7", True)[0][0])
            result['checks']['ledger_matches_user'] = used == sum(sum(row) for row in accounted.values())
            result['checks']['rss_mb'] = {'sevenboard': E.hwm(panel.pid), 'v2bx': E.hwm(runtime.pid)}
            result['status'] = 'PASS' if (all(c['wire'] == 'PASS' for c in result['cases'])
                and result['checks']['all_nodes_metered'] and result['checks']['ledger_matches_user']) else 'FAIL'
        except Exception as error:
            result['error_type'] = type(error).__name__
        finally:
            for process in reversed(processes):
                if process.poll() is None:
                    process.send_signal(signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
            for server in servers:
                server.shutdown()
                server.server_close()
            for name in ('panel.log', 'v2bx.log'):
                path = directory / name
                if path.exists():
                    result['checks'][name + '_tail'] = path.read_text(errors='replace')[-3000:].replace(TOKEN, '<fixture-token>').replace(url, '<test-url>')
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2))
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result['status'] == 'PASS' else 1


if __name__ == '__main__':
    raise SystemExit(main())
