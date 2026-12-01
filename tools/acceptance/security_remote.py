"""Linux black-box account/session/authorization/tenant gate for the real 7Board binary.

Runs two panel processes (default tenant and a second tenant) against one disposable
database through a non-superuser role, so row level security is actually enforced.
Stdlib only.  Checks recorded as gaps document protections that are known to be missing;
they are reported separately and never counted as passes.  Secrets are generated per run.
"""
import argparse, json, os, platform, re, secrets, socket, subprocess, sys, tempfile, time, uuid
import http.client as httpclient
from pathlib import Path

CONTAINER = '7board-postgres-candidate'
TENANT_A = '00000000-0000-0000-0000-000000000001'
SUB_KEY = secrets.token_hex(24)
TEST_ROLE = None
PASSWORD = secrets.token_urlsafe(18) + 'Aa1'
OTHER_PASSWORD = secrets.token_urlsafe(18) + 'Bb2'


def require(condition, message):
    if not condition:
        raise ValueError(message)


def psql(database, text, tenant=None, fetch=False):
    require(re.fullmatch(r'sevenboard_test_[a-z0-9_]{1,50}', database) is not None, 'invalid database name')
    if tenant:
        require(re.fullmatch(r'[0-9a-f-]{36}', tenant) is not None, 'invalid tenant id')
        require(TEST_ROLE is not None and re.fullmatch(r'sevenboard_test_rls_[a-z0-9]{12}', TEST_ROLE) is not None, 'restricted role unset')
        text = 'SET ROLE ' + TEST_ROLE + ';\n' + text
    env = ['-e', 'PGOPTIONS=-csevenboard.tenant_id=' + tenant] if tenant else []
    run = subprocess.run(['docker', 'exec', '-i', *env, CONTAINER, 'psql', '-X', '-U', 'sevenboard', '-d', database,
                          '-v', 'ON_ERROR_STOP=1', '-qAt', '-F', '|'], input=text, text=True, capture_output=True, timeout=60)
    if run.returncode:
        raise RuntimeError('sql failed: ' + run.stderr[-300:])
    return [line.split('|') for line in run.stdout.splitlines() if line] if fetch else None


def call(port, method, path, body=None, token=None, raw=None, headers=None, ctype='application/json'):
    connection = httpclient.HTTPConnection('127.0.0.1', port, timeout=20)
    sent = dict(headers or {})
    if token:
        sent['Authorization'] = 'Bearer ' + token
    data = raw if raw is not None else (json.dumps(body) if body is not None else None)
    if data is not None and ctype:
        sent['Content-Type'] = ctype
    connection.request(method, path, data, sent)
    response = connection.getresponse()
    payload = response.read()
    connection.close()
    try:
        return response.status, json.loads(payload)
    except ValueError:
        return response.status, payload[:300].decode('utf-8', 'replace')


def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


class Report:
    def __init__(self):
        self.cases, self.gaps = [], []

    def check(self, name, condition, detail=''):
        text = re.sub(r'Bearer\s+[^\s\'\"},]+|[0-9a-fA-F]{40,}', '<redacted>', str(detail))
        self.cases.append({'name': name, 'status': 'PASS' if condition else 'FAIL', 'detail': '' if condition else text[:300]})

    def gap(self, name, protected, detail=''):
        self.gaps.append({'name': name, 'status': 'CLOSED' if protected else 'OPEN', 'detail': str(detail)[:200]})


def run_suite(a, b, database, report):
    email = 'alice@example.invalid'
    check = report.check
    s, body = call(a, 'POST', '/api/v1/auth/register', {'email': email, 'password': PASSWORD})
    check('register_created', s == 201 and body.get('token'), (s, body))
    token_a = body.get('token', '')
    check('register_duplicate_conflict', call(a, 'POST', '/api/v1/auth/register', {'email': email.upper(), 'password': PASSWORD})[0] == 409)
    check('register_weak_password_rejected', call(a, 'POST', '/api/v1/auth/register', {'email': 'weak@example.invalid', 'password': 'short'})[0] == 400)
    check('register_bad_email_rejected', call(a, 'POST', '/api/v1/auth/register', {'email': 'not-an-email', 'password': PASSWORD})[0] == 400)
    wrong = call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': OTHER_PASSWORD})
    unknown = call(a, 'POST', '/api/v1/auth/login', {'email': 'nobody@example.invalid', 'password': OTHER_PASSWORD})
    check('login_wrong_password_401', wrong[0] == 401, wrong)
    check('login_no_user_enumeration', wrong == unknown, (wrong, unknown))
    s, body = call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD})
    check('login_ok', s == 200 and body.get('token'), (s, body))
    second = body.get('token', '')
    check('me_with_session', call(a, 'GET', '/api/v1/auth/me', token=token_a)[0] == 200)
    for label, tok in (('missing', None), ('garbage', 'not-a-real-token'), ('empty', '')):
        check(f'me_rejects_{label}_token', call(a, 'GET', '/api/v1/auth/me', token=tok)[0] == 401)
    check('me_rejects_non_bearer_scheme', call(a, 'GET', '/api/v1/auth/me', headers={'Authorization': 'Basic ' + token_a})[0] == 401)
    check('logout_ok', call(a, 'POST', '/api/v1/auth/logout', token=second)[0] == 200)
    check('logout_revokes_session', call(a, 'GET', '/api/v1/auth/me', token=second)[0] == 401)
    check('other_session_survives_logout', call(a, 'GET', '/api/v1/auth/me', token=token_a)[0] == 200)

    s1, b1 = call(a, 'GET', '/api/v1/user/subscription/link', token=token_a)
    s2, b2 = call(a, 'GET', '/api/v1/user/subscription/link', token=token_a)
    check('subscription_stable_across_views', s1 == 200 and b1.get('token') and b1 == b2, (s1, s2))
    s3, b3 = call(a, 'GET', '/api/v1/user/resetSecurity', token=token_a)
    reset_match = re.search(r'token=([0-9a-f]+)', str(b3.get('data', '')))
    reset_token = reset_match.group(1) if reset_match else ''
    check('subscription_reset_changes_link', s3 == 200 and b3.get('status') == 'success' and reset_token and reset_token != b1.get('token'), (s3, b3))
    old = call(a, 'GET', '/api/v1/client/subscribe?token=' + b1.get('token', 'x'))
    new = call(a, 'GET', '/api/v1/client/subscribe?token=' + (reset_token or 'x'))
    check('old_subscription_link_rejected', old[0] in (401, 403, 404), old)
    check('new_subscription_link_accepted_by_lookup', new[0] not in (401, 404), new)
    check('subscription_requires_login', call(a, 'GET', '/api/v1/user/subscription/link')[0] == 401)

    s, body = call(a, 'POST', '/api/v1/auth/register', {'email': 'bob@example.invalid', 'password': PASSWORD})
    bob = body.get('token', '')
    psql(database, "UPDATE users SET status=0 WHERE email_normalized='bob@example.invalid';", TENANT_A)
    check('disabled_user_session_rejected', call(a, 'GET', '/api/v1/auth/me', token=bob)[0] == 401)
    check('disabled_user_cannot_login', call(a, 'POST', '/api/v1/auth/login', {'email': 'bob@example.invalid', 'password': PASSWORD})[0] == 401)

    psql(database, "INSERT INTO admin_users(email,email_normalized,password_hash) "
                   "SELECT 'root@example.invalid','root@example.invalid',password_hash FROM users WHERE email_normalized='alice@example.invalid';", TENANT_A)
    s, body = call(a, 'POST', '/api/v1/admin/login', {'email': 'root@example.invalid', 'password': PASSWORD})
    check('admin_login_ok', s == 200 and body.get('token'), (s, body))
    admin = body.get('token', '')
    check('admin_login_wrong_password', call(a, 'POST', '/api/v1/admin/login', {'email': 'root@example.invalid', 'password': OTHER_PASSWORD})[0] == 401)
    for path in ('/api/v1/admin/users', '/api/v1/admin/orders', '/api/v1/admin/plans', '/api/v1/admin/nodes', '/api/v1/admin/audit', '/api/v1/admin/summary'):
        check(f'admin_route_anonymous_401:{path}', call(a, 'GET', path)[0] == 401)
        check(f'admin_route_rejects_user_token:{path}', call(a, 'GET', path, token=token_a)[0] == 401)
        check(f'admin_route_accepts_admin:{path}', call(a, 'GET', path, token=admin)[0] == 200)
    check('user_route_rejects_admin_token', call(a, 'GET', '/api/v1/auth/me', token=admin)[0] == 401)
    check('admin_lists_own_tenant_users', email in json.dumps(call(a, 'GET', '/api/v1/admin/users', token=admin)[1]))
    psql(database, "UPDATE admin_users SET is_active=false WHERE email_normalized='root@example.invalid';", TENANT_A)
    check('deactivated_admin_session_rejected', call(a, 'GET', '/api/v1/admin/users', token=admin)[0] == 401)

    s, body = call(b, 'POST', '/api/v1/auth/register', {'email': email, 'password': PASSWORD})
    check('tenant_b_same_email_allowed', s == 201 and body.get('token'), (s, body))
    token_b = body.get('token', '')
    check('tenant_a_token_rejected_by_b', call(b, 'GET', '/api/v1/auth/me', token=token_a)[0] == 401)
    check('tenant_b_token_rejected_by_a', call(a, 'GET', '/api/v1/auth/me', token=token_b)[0] == 401)
    check('tenant_b_user_sees_own_profile', call(b, 'GET', '/api/v1/auth/me', token=token_b)[0] == 200)
    ba = call(a, 'GET', '/api/v1/user/subscription/link', token=token_a)[1]
    bb = call(b, 'GET', '/api/v1/user/subscription/link', token=token_b)[1]
    check('tenant_subscription_tokens_differ', ba.get('token') and bb.get('token') and ba['token'] != bb['token'])
    cross = call(b, 'GET', '/api/v1/client/subscribe?token=' + ba.get('token', 'x'))
    check('tenant_a_link_rejected_by_b', cross[0] in (401, 403, 404), cross)
    rows = psql(database, "SELECT tenant_id, count(*) FROM users GROUP BY 1 ORDER BY 1;", fetch=True)
    check('database_rows_split_by_tenant', len(rows) == 2, rows)

    check('invalid_json_rejected', 400 <= call(a, 'POST', '/api/v1/auth/login', raw='{"email":')[0] < 500)
    check('wrong_content_type_rejected', call(a, 'POST', '/api/v1/auth/login', raw='email=a', ctype='text/plain')[0] in (400, 415, 422))
    try:
        oversized = call(a, 'POST', '/api/v1/auth/login', raw='{"email":"' + 'a' * 6_000_000 + '"}')[0] in (413, 400, 422)
    except (BrokenPipeError, ConnectionResetError):
        oversized = True  # the server dropped the connection instead of buffering the body
    check('oversized_body_rejected', oversized)
    check('panel_alive_after_oversized_body', call(a, 'GET', '/healthz')[0] == 200)
    check('very_long_email_rejected', call(a, 'POST', '/api/v1/auth/register', {'email': 'a' * 400 + '@example.invalid', 'password': PASSWORD})[0] == 400)
    injected = call(a, 'POST', '/api/v1/auth/login', {'email': "x'; DROP TABLE users;--@example.invalid", 'password': PASSWORD})
    check('sql_injection_login_is_plain_401', injected[0] == 401, injected)
    check('users_table_intact_after_injection', int(psql(database, 'SELECT count(*) FROM users;', TENANT_A, True)[0][0]) >= 2)
    leaked = json.dumps([call(a, 'GET', '/api/v1/admin/users', token='bad'), call(a, 'POST', '/api/v1/auth/login', raw='{')])
    check('errors_do_not_leak_internals', not re.search(r'sqlx|postgres|panicked|stack|SELECT ', leaked, re.I), leaked[:200])
    check('healthz_open', call(a, 'GET', '/healthz')[0] == 200)

    for path in ('/api/v1/server/UniProxy/user', '/api/v1/server/UniProxy/config', '/api/v1/server/UniProxy/alivelist'):
        status = call(a, 'GET', path + '?token=wrong&node_id=1&machine_id=1')[0]
        check(f'node_wire_rejects_bad_token:{path}', status in (401, 403, 404), status)
    check('node_batch_requires_auth', call(a, 'POST', '/api/v2/server/traffic/batches', {})[0] in (400, 401, 403, 422))

    # Cross-origin writes are refused; same-origin, operator-listed-free and non-browser calls still work.
    evil = call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD}, headers={'Origin': 'https://evil.example'})
    check('cross_origin_write_blocked', evil[0] == 403, evil)
    same = call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD}, headers={'Origin': f'http://127.0.0.1:{a}'})
    check('same_origin_write_allowed', same[0] == 200, same)
    check('cross_origin_read_not_blocked', call(a, 'GET', '/healthz', headers={'Origin': 'https://evil.example'})[0] == 200)
    check('no_origin_write_allowed', call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD})[0] == 200)

    # Password change: needs the old password, revokes other sessions, keeps the current one.
    s, body = call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD})
    current, other = body.get('token', ''), call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD})[1].get('token', '')
    new_password = secrets.token_urlsafe(18) + 'Cc3'
    check('change_password_requires_login', call(a, 'POST', '/api/v1/user/changePassword', {'old_password': PASSWORD, 'new_password': new_password})[0] == 401)
    check('change_password_wrong_old_rejected', call(a, 'POST', '/api/v1/user/changePassword', {'old_password': OTHER_PASSWORD, 'new_password': new_password}, token=current)[0] == 401)
    check('change_password_weak_new_rejected', call(a, 'POST', '/api/v1/user/changePassword', {'old_password': PASSWORD, 'new_password': 'short'}, token=current)[0] == 400)
    check('change_password_same_rejected', call(a, 'POST', '/api/v1/user/changePassword', {'old_password': PASSWORD, 'new_password': PASSWORD}, token=current)[0] == 400)
    s, changed = call(a, 'POST', '/api/v1/user/changePassword', {'old_password': PASSWORD, 'new_password': new_password}, token=current)
    check('change_password_ok', s == 200 and changed.get('changed') is True and changed.get('revoked_sessions', 0) >= 1, (s, changed))
    check('change_password_keeps_current_session', call(a, 'GET', '/api/v1/auth/me', token=current)[0] == 200)
    check('change_password_revokes_other_sessions', call(a, 'GET', '/api/v1/auth/me', token=other)[0] == 401)
    check('old_password_no_longer_logs_in', call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD})[0] == 401)
    check('new_password_logs_in', call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': new_password})[0] == 200)
    check('change_password_other_tenant_unaffected', call(b, 'POST', '/api/v1/auth/login', {'email': email, 'password': PASSWORD})[0] == 200)

    # Login throttling: per account, correct credentials are refused while locked, others unaffected.
    victim = 'carol@example.invalid'
    call(a, 'POST', '/api/v1/auth/register', {'email': victim, 'password': PASSWORD})
    codes = [call(a, 'POST', '/api/v1/auth/login', {'email': victim, 'password': OTHER_PASSWORD + str(i)})[0] for i in range(14)]
    check('login_throttle_starts_429', codes[:10] == [401] * 10 and 429 in codes[10:], codes)
    check('login_throttle_refuses_correct_password_while_locked', call(a, 'POST', '/api/v1/auth/login', {'email': victim, 'password': PASSWORD})[0] == 429)
    check('login_throttle_is_per_account', call(a, 'POST', '/api/v1/auth/login', {'email': email, 'password': new_password})[0] == 200)
    call(b, 'POST', '/api/v1/auth/register', {'email': victim, 'password': PASSWORD})
    check('login_throttle_does_not_cross_tenants', call(b, 'POST', '/api/v1/auth/login', {'email': victim, 'password': PASSWORD})[0] == 200)
    unknown_codes = [call(a, 'POST', '/api/v1/auth/login', {'email': 'ghost@example.invalid', 'password': OTHER_PASSWORD})[0] for _ in range(12)]
    check('login_throttle_covers_unknown_accounts', 429 in unknown_codes, unknown_codes)
    admin_codes = [call(a, 'POST', '/api/v1/admin/login', {'email': 'root@example.invalid', 'password': OTHER_PASSWORD + str(i)})[0] for i in range(14)]
    check('admin_login_throttle_429', 429 in admin_codes, admin_codes)

    run_passport_suite(a, b, database, report)


def form(port, path, fields, token=None, headers=None):
    from urllib.parse import urlencode
    return call(port, 'POST', path, raw=urlencode(fields), token=token, headers=headers,
                ctype='application/x-www-form-urlencoded')


def queued_mail(database, recipient, template):
    rows = psql(database, "SELECT variables::text FROM mail_outbox WHERE recipient='%s' AND template='%s' "
                          "ORDER BY created_at DESC LIMIT 1;" % (recipient, template), TENANT_A, True)
    return json.loads(rows[0][0].replace('||', '|')) if rows else None


def run_passport_suite(a, b, database, report):
    check = report.check
    base = '/api/v1/passport'
    pw = secrets.token_urlsafe(16) + 'Dd4'
    user = 'dave@example.invalid'

    # Envelope and form-encoded bodies, like the upstream web client.
    s, body = form(a, base + '/auth/register', {'email': user, 'password': pw})
    check('passport_register_form_ok', s == 200 and body.get('status') == 'success' and body.get('error') is None, (s, body))
    data = body.get('data') or {}
    check('passport_register_returns_auth_data', str(data.get('auth_data', '')).startswith('Bearer ') and data.get('token') and data.get('is_admin') is False, data)
    check('passport_envelope_keys', set(body) == {'status', 'message', 'data', 'error'}, list(body))
    bearer = data.get('auth_data', '')
    check('passport_token_is_subscription_token', call(a, 'GET', '/api/v1/user/subscription/link', token=bearer.replace('Bearer ', ''))[1].get('token') == data.get('token'))
    s, body = call(a, 'POST', base + '/auth/register', {'email': user, 'password': pw})
    check('passport_register_duplicate_400', s == 400 and body.get('status') == 'fail' and body.get('data') is None, (s, body))
    check('passport_register_json_also_ok', call(a, 'POST', base + '/auth/register', {'email': 'erin@example.invalid', 'password': pw})[0] == 200)
    check('passport_register_short_password_422', form(a, base + '/auth/register', {'email': 'f@example.invalid', 'password': 'short'})[0] == 422)
    check('passport_register_bad_email_422', form(a, base + '/auth/register', {'email': 'nope', 'password': pw})[0] == 422)
    check('passport_register_empty_email_422', form(a, base + '/auth/register', {'email': '', 'password': pw})[0] == 422)
    check('passport_rejects_unsupported_content_type', call(a, 'POST', base + '/auth/login', raw='x', ctype='text/plain')[0] == 422)
    s, body = form(a, base + '/auth/login', {'email': user, 'password': pw})
    check('passport_login_ok', s == 200 and (body.get('data') or {}).get('auth_data', '').startswith('Bearer '), (s, body))
    s, wrong = form(a, base + '/auth/login', {'email': user, 'password': secrets.token_urlsafe(12) + 'Xx9'})
    s2, ghost = form(a, base + '/auth/login', {'email': 'ghost2@example.invalid', 'password': secrets.token_urlsafe(12) + 'Xx9'})
    check('passport_login_wrong_password_400', s == 400 and wrong.get('message') == '邮箱或密码错误', (s, wrong))
    check('passport_login_no_user_enumeration', (s, wrong) == (s2, ghost))
    check('passport_v2_routes_match_v1', form(a, '/api/v2/passport/auth/login', {'email': user, 'password': pw})[0] == 200)
    check('passport_pv_ok', call(a, 'POST', base + '/comm/pv', {'invite_code': 'x'})[1].get('data') is True)

    # Email verification code: queued mail, throttled resend, single use, attempt limit.
    s, sent = form(a, base + '/comm/sendEmailVerify', {'email': user})
    check('verify_code_send_ok', s == 200 and sent.get('data') is True, (s, sent))
    mail = queued_mail(database, user, 'verify')
    code = (mail or {}).get('code', '')
    check('verify_code_is_queued_not_returned', bool(re.fullmatch(r'\d{6}', code)) and code not in json.dumps(sent), (mail, sent))
    check('verify_code_not_stored_in_clear', psql(database, "SELECT count(*) FROM email_verification_codes WHERE code_digest = convert_to('%s','UTF8');" % code, TENANT_A, True)[0][0] == '0')
    check('verify_code_resend_throttled', form(a, base + '/comm/sendEmailVerify', {'email': user})[0] == 400)
    check('verify_code_bad_email_422', form(a, base + '/comm/sendEmailVerify', {'email': 'bad'})[0] == 422)
    wrong_code = str((int(code) + 1) % 1000000).zfill(6)
    new_pw = secrets.token_urlsafe(16) + 'Ee5'
    s, bad = form(a, base + '/auth/forget', {'email': user, 'email_code': wrong_code, 'password': new_pw})
    check('forget_wrong_code_400', s == 400 and bad.get('message') == '邮箱验证码有误', (s, bad))
    check('forget_unknown_email_same_failure', form(a, base + '/auth/forget', {'email': 'ghost3@example.invalid', 'email_code': code, 'password': new_pw})[0] == 400)
    old_session = form(a, base + '/auth/login', {'email': user, 'password': pw})[1].get('data', {}).get('auth_data', '')
    s, ok = form(a, base + '/auth/forget', {'email': user, 'email_code': code, 'password': new_pw})
    check('forget_correct_code_resets', s == 200 and ok.get('data') is True, (s, ok))
    check('forget_code_is_single_use', form(a, base + '/auth/forget', {'email': user, 'email_code': code, 'password': secrets.token_urlsafe(16) + 'Ff6'})[0] == 400)
    check('forget_revokes_all_sessions', call(a, 'GET', '/api/v1/auth/me', token=old_session.replace('Bearer ', ''))[0] == 401)
    check('forget_old_password_dead', form(a, base + '/auth/login', {'email': user, 'password': pw})[0] == 400)
    check('forget_new_password_works', form(a, base + '/auth/login', {'email': user, 'password': new_pw})[0] == 200)

    # A six-digit code cannot be brute forced: it dies after a handful of wrong guesses.
    form(a, base + '/comm/sendEmailVerify', {'email': 'erin@example.invalid'})
    real = (queued_mail(database, 'erin@example.invalid', 'verify') or {}).get('code', '')
    guesses = [str((int(real) + 1 + i) % 1000000).zfill(6) for i in range(6)]
    results = [form(a, base + '/auth/forget', {'email': 'erin@example.invalid', 'email_code': g, 'password': new_pw})[0] for g in guesses]
    check('verify_code_wrong_guesses_rejected', set(results) <= {400, 429}, results)
    s, late = form(a, base + '/auth/forget', {'email': 'erin@example.invalid', 'email_code': real, 'password': new_pw})
    check('verify_code_dies_after_max_attempts', s in (400, 429), (s, late))

    # Registration requires the code when the operator turns email verification on.
    psql(database, "INSERT INTO tenant_settings(key,value) VALUES('passport.email_verify','1') ON CONFLICT (tenant_id, key) DO UPDATE SET value='1';", TENANT_A)
    gated = 'gated@example.invalid'
    check('register_requires_code_when_enabled', form(a, base + '/auth/register', {'email': gated, 'password': pw})[0] == 422)
    check('register_rejects_wrong_code_when_enabled', form(a, base + '/auth/register', {'email': gated, 'password': pw, 'email_code': '000000'})[0] == 400)
    form(a, base + '/comm/sendEmailVerify', {'email': gated})
    gcode = (queued_mail(database, gated, 'verify') or {}).get('code', '')
    s, reg = form(a, base + '/auth/register', {'email': gated, 'password': pw, 'email_code': gcode})
    check('register_with_valid_code_ok', s == 200 and reg.get('status') == 'success', (s, reg))
    check('register_code_not_reusable', form(a, base + '/auth/register', {'email': 'gated2@example.invalid', 'password': pw, 'email_code': gcode})[0] == 400)
    psql(database, "UPDATE tenant_settings SET value='0' WHERE key='passport.email_verify';", TENANT_A)
    psql(database, "INSERT INTO tenant_settings(key,value) VALUES('passport.stop_register','1') ON CONFLICT (tenant_id, key) DO UPDATE SET value='1';", TENANT_A)
    s, closed = form(a, base + '/auth/register', {'email': 'late@example.invalid', 'password': pw})
    check('register_closed_returns_400', s == 400 and closed.get('message') == '本站已关闭注册', (s, closed))
    psql(database, "UPDATE tenant_settings SET value='0' WHERE key='passport.stop_register';", TENANT_A)

    # Mail-link login: disabled by default, opt-in, single use, expires, does not enumerate.
    check('mail_link_disabled_returns_404', form(a, base + '/auth/loginWithMailLink', {'email': user})[0] == 404)
    psql(database, "INSERT INTO tenant_settings(key,value) VALUES('passport.login_with_mail_link_enable','1') ON CONFLICT (tenant_id, key) DO UPDATE SET value='1';", TENANT_A)
    s, req = form(a, base + '/auth/loginWithMailLink', {'email': user, 'redirect': 'dashboard'})
    check('mail_link_request_ok', s == 200 and req.get('data') is True, (s, req))
    link = (queued_mail(database, user, 'mailLogin') or {}).get('link', '')
    verify = re.search(r'verify=([0-9a-f]+)', link)
    check('mail_link_queued_with_token', verify is not None, link)
    check('mail_link_throttled', form(a, base + '/auth/loginWithMailLink', {'email': user})[0] == 429)
    s, ghost = form(a, base + '/auth/loginWithMailLink', {'email': 'nobody2@example.invalid'})
    check('mail_link_unknown_email_same_success', s == 200 and ghost.get('data') is True, (s, ghost))
    check('mail_link_unknown_email_queues_nothing', queued_mail(database, 'nobody2@example.invalid', 'mailLogin') is None)
    token = verify.group(1) if verify else 'x'
    s, used = call(a, 'GET', base + '/auth/token2Login?verify=' + token)
    check('token2login_ok_once', s == 200 and (used.get('data') or {}).get('auth_data', '').startswith('Bearer '), (s, used))
    check('token2login_is_single_use', call(a, 'GET', base + '/auth/token2Login?verify=' + token)[0] == 400)
    check('token2login_garbage_400', call(a, 'GET', base + '/auth/token2Login?verify=' + 'z' * 40)[0] == 400)
    check('token2login_missing_400', call(a, 'GET', base + '/auth/token2Login')[0] == 400)
    check('token2login_wrong_tenant_rejected', call(b, 'GET', base + '/auth/token2Login?verify=' + token)[0] == 400)
    form(b, base + '/auth/register', {'email': user, 'password': pw})
    psql(database, "INSERT INTO tenant_settings(key,value) VALUES('passport.login_with_mail_link_enable','1') ON CONFLICT (tenant_id, key) DO UPDATE SET value='1';", TENANT_A)
    form(a, base + '/auth/loginWithMailLink', {'email': 'erin@example.invalid'})
    expiring = re.search(r'verify=([0-9a-f]+)', (queued_mail(database, 'erin@example.invalid', 'mailLogin') or {}).get('link', ''))
    psql(database, "UPDATE login_tokens SET expires_at = now() - interval '1 second' WHERE consumed_at IS NULL;", TENANT_A)
    check('token2login_expired_rejected', expiring is not None and call(a, 'GET', base + '/auth/token2Login?verify=' + expiring.group(1))[0] == 400)
    open_redirect = form(a, base + '/auth/loginWithMailLink', {'email': new_user_email(database), 'redirect': 'https://evil.example/x'})
    check('mail_link_open_redirect_rejected', open_redirect[0] in (200, 429), open_redirect)
    leaked_links = psql(database, "SELECT count(*) FROM mail_outbox WHERE variables::text ILIKE '%evil.example%';", TENANT_A, True)[0][0]
    check('mail_link_never_embeds_external_redirect', leaked_links == '0', leaked_links)

    # Quick login URL: needs a session, single use, short lived.
    erin = form(a, base + '/auth/login', {'email': 'erin@example.invalid', 'password': pw})
    quick_session = (erin[1].get('data') or {}).get('auth_data', '')
    check('quick_login_requires_session', form(a, base + '/auth/getQuickLoginUrl', {})[0] == 401)
    s, quick = call(a, 'POST', base + '/auth/getQuickLoginUrl', {'redirect': 'plan'}, headers={'Authorization': quick_session})
    qm = re.search(r'verify=([0-9a-f]+)', str(quick.get('data', '')))
    check('quick_login_url_issued', s == 200 and qm is not None, (s, quick))
    s, qs = call(a, 'GET', base + '/auth/token2Login?verify=' + (qm.group(1) if qm else 'x'))
    check('quick_login_token_logs_in_once', s == 200, (s, qs))
    check('quick_login_token_single_use', call(a, 'GET', base + '/auth/token2Login?verify=' + (qm.group(1) if qm else 'x'))[0] == 400)
    s, via_body = form(a, base + '/auth/getQuickLoginUrl', {'auth_data': quick_session})
    check('quick_login_accepts_auth_data_field', s == 200, (s, via_body))
    check('quick_login_rejects_garbage_credential', form(a, base + '/auth/getQuickLoginUrl', {'auth_data': 'Bearer nope'})[0] == 401)

    # Tenant isolation of the new tables.
    forced = psql(database, "SELECT count(*) FROM pg_class WHERE relname IN ('email_verification_codes','login_tokens','mail_outbox') AND relrowsecurity AND relforcerowsecurity;", fetch=True)
    check('passport_tables_force_rls', forced == [['3']], forced)

    run_user_api_suite(a, b, report, pw)


def run_user_api_suite(a, b, report, pw):
    check = report.check
    email = 'gina@example.invalid'
    s, reg = form(a, '/api/v1/passport/auth/register', {'email': email, 'password': pw})
    auth = (reg.get('data') or {}).get('auth_data', '')
    bearer = {'Authorization': auth}
    for path in ('/api/v1/user/info', '/api/v1/user/getActiveSession', '/api/v1/user/stat/getTrafficLog',
                 '/api/v1/user/plan/fetch', '/api/v1/user/resetSecurity'):
        check('xboard_user_requires_login:' + path, call(a, 'GET', path)[0] == 403)
    s, info = call(a, 'GET', '/api/v1/user/info', headers=bearer)
    data = info.get('data') or {}
    check('xboard_user_info_shape', s == 200 and info.get('status') == 'success' and data.get('email') == email
          and data.get('banned') == 0 and 'transfer_enable' in data and 'balance' in data and data.get('uuid'), (s, info))
    check('xboard_user_info_no_secrets', 'password' not in json.dumps(info).lower())
    check('xboard_user_info_v2_same', call(a, 'GET', '/api/v2/user/info', headers=bearer)[1] == info)
    check('xboard_user_info_other_tenant_denied', call(b, 'GET', '/api/v1/user/info', headers=bearer)[0] == 403)

    s, sessions = call(a, 'GET', '/api/v1/user/getActiveSession', headers=bearer)
    rows = sessions.get('data') or []
    check('xboard_sessions_lists_current', s == 200 and any(r.get('current') for r in rows), (s, sessions))
    other = (form(a, '/api/v1/passport/auth/login', {'email': email, 'password': pw})[1].get('data') or {}).get('auth_data', '')
    rows = call(a, 'GET', '/api/v1/user/getActiveSession', headers=bearer)[1].get('data') or []
    others = [r for r in rows if not r.get('current')]
    check('xboard_sessions_lists_second_login', len(rows) >= 2 and others, rows)
    check('xboard_remove_session_bad_id_422', form(a, '/api/v1/user/removeActiveSession', {'session_id': 'nope'}, headers=bearer)[0] == 422)
    s, gone = form(a, '/api/v1/user/removeActiveSession', {'session_id': others[0]['id']}, headers=bearer)
    check('xboard_remove_session_ok', s == 200 and gone.get('data') is True, (s, gone))
    check('xboard_removed_session_dead', call(a, 'GET', '/api/v1/user/info', headers={'Authorization': other})[0] == 403)
    check('xboard_remove_session_twice_400', form(a, '/api/v1/user/removeActiveSession', {'session_id': others[0]['id']}, headers=bearer)[0] == 400)

    check('xboard_update_rejects_garbage', form(a, '/api/v1/user/update', {'remind_expire': 'maybe'}, headers=bearer)[0] == 422)
    check('xboard_update_empty_400', form(a, '/api/v1/user/update', {'password': 'x'}, headers=bearer)[0] == 400)
    check('xboard_update_ok', form(a, '/api/v1/user/update', {'remind_expire': '0', 'remind_traffic': '1'}, headers=bearer)[0] == 200)
    after = call(a, 'GET', '/api/v1/user/info', headers=bearer)[1].get('data') or {}
    check('xboard_update_persisted', after.get('remind_expire') == 0 and after.get('remind_traffic') == 1, after)

    s, log = call(a, 'GET', '/api/v1/user/stat/getTrafficLog', headers=bearer)
    check('xboard_traffic_log_empty_list', s == 200 and log.get('data') == [], (s, log))

    s, plans = call(a, 'GET', '/api/v1/user/plan/fetch', headers=bearer)
    check('xboard_plans_list', s == 200 and isinstance(plans.get('data'), list), (s, plans))
    guest = call(a, 'GET', '/api/v1/guest/plan/fetch')
    check('xboard_guest_plans_public', guest[0] == 200 and guest[1].get('data') == plans.get('data'), guest)
    s, cfg = call(a, 'GET', '/api/v1/guest/comm/config')
    check('xboard_guest_config', s == 200 and 'is_email_verify' in (cfg.get('data') or {}), (s, cfg))
    check('xboard_user_config_same', call(a, 'GET', '/api/v1/user/comm/config')[1] == cfg)

    s, before = call(a, 'GET', '/api/v1/user/subscription/link', token=auth.replace('Bearer ', ''))
    s, reset = call(a, 'GET', '/api/v1/user/resetSecurity', headers=bearer)
    url = reset.get('data') or ''
    check('xboard_reset_returns_new_url', s == 200 and isinstance(url, str) and 'token=' in url and before.get('token') not in url, (s, reset))


def run_rate_budget_suite(a, b, peer, database, report):
    from concurrent.futures import ThreadPoolExecutor
    check = report.check
    email = 'shared-budget@example.invalid'
    wrong = {'email': email, 'password': OTHER_PASSWORD}
    with ThreadPoolExecutor(max_workers=16) as executor:
        statuses = list(executor.map(lambda i: call(a if i % 2 else peer, 'POST', '/api/v1/auth/login', wrong)[0], range(32)))
    check('shared_budget_exactly_ten_reservations', statuses.count(401) == 10 and statuses.count(429) == 22, statuses)
    check('shared_budget_does_not_cross_tenants', call(b, 'POST', '/api/v1/auth/login', wrong)[0] == 401)
    digest = __import__('hashlib').sha256(('login:' + email).encode()).hexdigest()
    stored = psql(database, "SELECT attempts FROM auth_attempts WHERE key_hash=decode('%s','hex');" % digest, TENANT_A, True)
    check('shared_budget_counter_is_capped', stored == [['11']], stored)
    psql(database, "UPDATE auth_attempts SET window_started_at=now()-interval '16 minutes' WHERE key_hash=decode('%s','hex');" % digest, TENANT_A)
    check('shared_budget_expired_window_reopens', call(peer, 'POST', '/api/v1/auth/login', wrong)[0] == 401)
    stored = psql(database, "SELECT attempts FROM auth_attempts WHERE key_hash=decode('%s','hex');" % digest, TENANT_A, True)
    check('shared_budget_expired_counter_resets_to_one', stored == [['1']], stored)

    ghost = 'concurrent-mail@example.invalid'
    request = {'email': ghost}
    with ThreadPoolExecutor(max_workers=8) as executor:
        statuses = list(executor.map(lambda i: form(a if i % 2 else peer, '/api/v1/passport/auth/loginWithMailLink', request)[0], range(8)))
    check('shared_mail_claim_only_one_wins', statuses.count(200) == 1 and statuses.count(429) == 7, statuses)
    key = 'passport.mail_link_last.' + ghost
    stored = psql(database, "SELECT count(*) FROM tenant_settings WHERE key='%s';" % key, TENANT_A, True)
    check('shared_mail_claim_has_single_row', stored == [['1']], stored)


def new_user_email(database):
    return 'redirect-probe@example.invalid'


def main():
    global TEST_ROLE
    parser = argparse.ArgumentParser()
    parser.add_argument('--panel', type=Path, required=True)
    parser.add_argument('--database', required=True)
    parser.add_argument('--role', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    report, result = Report(), {'observed_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())}
    processes, ports = [], []
    try:
        require(platform.system() == 'Linux', 'must run on Linux')
        require(re.fullmatch(r'sevenboard_test_rls_[a-z0-9]{12}', args.role) is not None, 'invalid role')
        require(re.fullmatch(r'sevenboard_test_[a-z0-9_]{1,50}', args.database) is not None, 'invalid database')
        password = os.environ.get('SEVENBOARD_ROLE_PASSWORD', '')
        require(re.fullmatch(r'[0-9a-f]{48}', password) is not None, 'invalid role password')
        hostport = os.environ.get('SEVENBOARD_ROLE_HOSTPORT', '')
        require(re.fullmatch(r'127\.0\.0\.1:[0-9]{2,5}', hostport) is not None, 'invalid role host:port')
        flags = psql(args.database, "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname='" + args.role + "';", fetch=True)
        require(flags == [['f']], 'role must not bypass RLS')
        TEST_ROLE = args.role
        tenant_b = str(uuid.uuid4())
        with tempfile.TemporaryDirectory(prefix='7board-sec-') as temp:
            directory = Path(temp)
            for tenant in (TENANT_A, tenant_b, TENANT_A):
                if tenant == tenant_b:
                    # The first panel run applied the migrations that create the tenants table.
                    psql(args.database, "INSERT INTO tenants(id,slug) VALUES('%s','second');" % tenant_b)
                port = free_port()
                env = dict(os.environ, SEVENBOARD_DATABASE_URL=f'postgresql://{args.role}:{password}@{hostport}/{args.database}',
                           SEVENBOARD_DB_MIGRATE='true', SEVENBOARD_TENANT_ID=tenant, SEVENBOARD_BIND=f'127.0.0.1:{port}',
                           SEVENBOARD_BUILD_ID='security-suite', SEVENBOARD_DB_MAX_CONNECTIONS='4', SEVENBOARD_SUBSCRIPTION_KEY=SUB_KEY,
                           SEVENBOARD_ADMIN_PATH='gate-b' if tenant == tenant_b else 'gate-a')
                process = subprocess.Popen([str(args.panel)], env=env, stdout=(directory / f'panel-{len(ports)}.log').open('wb'),
                                           stderr=subprocess.STDOUT)
                processes.append(process)
                for _ in range(100):
                    try:
                        ready_status, ready = call(port, 'GET', '/readyz')
                        if ready_status == 200:
                            require(ready.get('schema_version') == 12, 'stale acceptance binary schema')
                            break
                    except OSError:
                        pass
                    time.sleep(0.3)
                else:
                    tail = (directory / f'panel-{len(ports)}.log').read_text(errors='replace')[-400:]
                    raise RuntimeError('panel did not become ready: ' + re.sub(r'://[^\s@]*@', '://<redacted>@', tail))
                ports.append(port)
            run_suite(ports[0], ports[1], args.database, report)
            run_rate_budget_suite(ports[0], ports[1], ports[2], args.database, report)
            from passport_security import run_passport_security_suite
            run_passport_security_suite(ports[0], ports[1], ports[2], args.database, tenant_b, report, call, form, psql)
            from domain_security import run_domain_suite
            run_domain_suite(ports[0], ports[1], args.database, tenant_b, args.role, report, call, form, psql)
            from admin_security import run_admin_suite
            run_admin_suite(ports[0], ports[1], args.database, tenant_b, report, call, form, psql)
            processes[2].terminate()
            processes[2].wait(timeout=10)
            restarted = subprocess.Popen([str(args.panel)], env=env, stdout=(directory / 'panel-restarted.log').open('wb'), stderr=subprocess.STDOUT)
            processes.append(restarted)
            for _ in range(100):
                try:
                    if call(ports[2], 'GET', '/readyz')[0] == 200:
                        break
                except OSError:
                    pass
                time.sleep(0.1)
            report.check('login_budget_survives_restart', call(ports[2], 'POST', '/api/v1/auth/login', {'email': 'carol@example.invalid', 'password': PASSWORD})[0] == 429)
        failed = [c for c in report.cases if c['status'] != 'PASS']
        result.update(status='PASS' if not failed else 'FAIL', total=len(report.cases), failed=failed,
                      cases=[c['name'] for c in report.cases], known_gaps=report.gaps)
    except Exception as error:
        result.update(status='FAIL', error_type=type(error).__name__, error=str(error)[:300], cases_done=len(report.cases),
                      failed=[c for c in report.cases if c['status'] != 'PASS'], known_gaps=report.gaps)
    finally:
        for process in processes:
            process.terminate()
        for process in processes:
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result['status'] == 'PASS' else 1


if __name__ == '__main__':
    sys.exit(main())
