"""Independent black-box regression gate for the passport email-verification surface.

Targets the confirmed `sendEmailVerify` TOCTOU window (the resend throttle is a read
outside the insert transaction, so two processes on one tenant can both win) and the
unbounded wrong-code attempt counter, and pins the invariants a fix must preserve:

  * the claim marker, the code row and the outbox row are written in one transaction, so
    an outbox insert failure rolls all three back;
  * a pre-upgrade "live code without a claim" window is still throttled, and a rejected
    request leaves no claim row behind;
  * a wrong registration code against an already-expired code does not burn an attempt.

Standard library only.  The live helpers (`call`, `form`, `psql`, `Report`) are injected
by the runner, so this module never imports the runner and never touches production code.
`run_passport_security_suite` is called with the two tenant-A panels (`a`, `peer`, two
processes on the same default tenant), the tenant-B panel (`b`), the disposable database,
tenant B id and the helpers.

Reporting rules honoured here:
  * verification codes, outbox bodies, addresses, SQL text and complete error strings never
    enter a report detail; assertions reduce to booleans, counts and status codes only.
  * a worker thread that raises records a sentinel status, so the aggregate check fails
    instead of being swallowed into a pass.
  * every mutation is scoped to a per-run marker address; settings are restored to their
    prior value and the temporary trigger/function is dropped in a finally block, so this
    suite never unconditionally disables another suite's fixture.
"""
import hashlib
import re
import secrets
import threading

TENANT_A = '00000000-0000-0000-0000-000000000001'
_UUID_RE = re.compile(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}')
SEND_PATH = '/api/v1/passport/comm/sendEmailVerify'
REGISTER_PATH = '/api/v1/passport/auth/register'
NATIVE_REGISTER_PATH = '/api/v1/auth/register'
EMAIL_VERIFY_KEY = 'passport.email_verify'
STOP_REGISTER_KEY = 'passport.stop_register'
CLAIM_PREFIX = 'passport.email_code_last.'


def _email(tag, marker):
    """Per-run address; the marker keeps every case on a distinct mailbox."""
    return 'wpsec-%s-%s@example.invalid' % (tag, marker)


def _lit(value):
    return "'" + str(value).replace("'", "''") + "'"


def _claim_key(email):
    """Claim marker the planned fix stores in tenant_settings for one address."""
    return CLAIM_PREFIX + hashlib.sha256(email.lower().encode('utf-8')).hexdigest()


def _is_truthy(text):
    return str(text).strip().strip('"').lower() in ('1', 'true')


def _scalar(rows):
    return rows[-1][0] if rows else None


def _count(psql, database, sql, tenant):
    """Scalar integer from a count/attempts query, or None when the query fails."""
    try:
        rows = psql(database, sql, tenant, True)
    except Exception:  # noqa: BLE001 - surfaced as a failed assertion, never as a pass
        return None
    value = _scalar(rows)
    if value is None:
        return None
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


def _queued_code(psql, database, email, tenant):
    """Newest queued verification code for a mailbox; kept in memory, never reported."""
    try:
        rows = psql(database, "SELECT variables->>'code' FROM mail_outbox "
                              "WHERE recipient=%s AND template='verify' "
                              "ORDER BY created_at DESC LIMIT 1;" % _lit(email), tenant, True)
    except Exception:  # noqa: BLE001
        return None
    value = _scalar(rows)
    return value if isinstance(value, str) and re.fullmatch(r'\d{6}', value) else None


def _setting_text(psql, database, key, tenant):
    """('ok', jsonb text or None), or ('error', None) when the read itself failed."""
    try:
        rows = psql(database, "SELECT value::text FROM tenant_settings "
                              "WHERE key=%s LIMIT 1;" % _lit(key), tenant, True)
    except Exception:  # noqa: BLE001
        return 'error', None
    return 'ok', (_scalar(rows) if rows else None)


def _race(form, requests):
    """Fire every (port, path, payload) request at once; sentinel 0 marks a dead worker."""
    statuses = [0] * len(requests)
    barrier = threading.Barrier(len(requests))

    def worker(index, port, path, payload):
        try:
            barrier.wait(timeout=20)
            statuses[index] = form(port, path, payload)[0]
        except Exception:  # noqa: BLE001 - a failed worker must fail the aggregate, not pass
            statuses[index] = 0

    threads = [threading.Thread(target=worker, args=(index, port, path, payload))
               for index, (port, path, payload) in enumerate(requests)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=40)
    return statuses


def run_passport_security_suite(a, b, peer, database, tenant_b, report, call, form, psql):
    check = report.check
    marker = secrets.token_hex(4)
    pw = secrets.token_urlsafe(16) + 'Zz7'
    check('passport_sec_tenant_b_format', bool(_UUID_RE.fullmatch(str(tenant_b or ''))))

    def count(sql, tenant):
        return _count(psql, database, sql, tenant)

    # --- 1. sendEmailVerify TOCTOU: two tenant-A processes, one fresh mailbox ------------
    race_email = _email('race', marker)
    race_payload = {'email': race_email}
    race_targets = [(a, SEND_PATH, race_payload)] * 4 + [(peer, SEND_PATH, race_payload)] * 4
    statuses = _race(form, race_targets)
    check('passport_sec_send_race_exactly_one_winner',
          statuses.count(200) == 1 and statuses.count(400) == 7,
          (statuses.count(200), statuses.count(400), statuses.count(503), len(statuses)))
    outbox_a = count("SELECT count(*) FROM mail_outbox "
                     "WHERE recipient=%s AND template='verify';" % _lit(race_email), TENANT_A)
    check('passport_sec_send_race_outbox_single', outbox_a == 1, outbox_a)
    code_a = count("SELECT count(*) FROM email_verification_codes "
                   "WHERE email_normalized=%s;" % _lit(race_email), TENANT_A)
    check('passport_sec_send_race_code_rows_single', code_a == 1, code_a)
    live_a = count("SELECT count(*) FROM email_verification_codes "
                   "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(race_email), TENANT_A)
    check('passport_sec_send_race_code_live_single', live_a == 1, live_a)

    # --- 2. the same address inside tenant B is independent ------------------------------
    s_b = form(b, SEND_PATH, race_payload)[0]
    check('passport_sec_send_tenant_b_same_email_ok', s_b == 200, s_b)
    b_outbox = count("SELECT count(*) FROM mail_outbox "
                     "WHERE recipient=%s AND template='verify';" % _lit(race_email), tenant_b)
    check('passport_sec_send_tenant_b_outbox_single', b_outbox == 1, b_outbox)
    b_live = count("SELECT count(*) FROM email_verification_codes "
                   "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(race_email), tenant_b)
    check('passport_sec_send_tenant_b_code_live_single', b_live == 1, b_live)
    s_a_throttled = form(a, SEND_PATH, race_payload)[0]
    check('passport_sec_send_tenant_a_still_throttled', s_a_throttled == 400, s_a_throttled)
    a_outbox_after_b = count("SELECT count(*) FROM mail_outbox "
                             "WHERE recipient=%s AND template='verify';" % _lit(race_email), TENANT_A)
    check('passport_sec_send_tenant_b_does_not_affect_a', a_outbox_after_b == 1, a_outbox_after_b)

    # --- 3. after the resend window reopens, still exactly one winner --------------------
    claim = _claim_key(race_email)
    try:
        # The resend cooldown scans every code row for the address (consumed or not), so age
        # the whole exclusive mailbox: a leftover consumed-but-recent row would otherwise keep
        # the mailbox throttled.  expires_at keeps its current semantics; the claim is untouched.
        psql(database, "UPDATE email_verification_codes SET created_at=now()-interval '61 seconds' "
                       "WHERE email_normalized=%s;" % _lit(race_email), TENANT_A)
        # Reopen the planned claim marker too; a no-op on an implementation without it.
        psql(database, "UPDATE tenant_settings SET updated_at=now()-interval '61 seconds' "
                       "WHERE key=%s;" % _lit(claim), TENANT_A)
    except Exception as error:  # noqa: BLE001
        check('passport_sec_expiry_fixture', False, type(error).__name__)
    else:
        check('passport_sec_expiry_fixture', True)
    statuses = _race(form, race_targets)
    check('passport_sec_send_race_after_expiry_one_winner',
          statuses.count(200) == 1 and statuses.count(400) == 7,
          (statuses.count(200), statuses.count(400), statuses.count(503), len(statuses)))
    outbox_cum = count("SELECT count(*) FROM mail_outbox "
                       "WHERE recipient=%s AND template='verify';" % _lit(race_email), TENANT_A)
    check('passport_sec_send_race_after_expiry_outbox_two', outbox_cum == 2, outbox_cum)
    live_after = count("SELECT count(*) FROM email_verification_codes "
                       "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(race_email), TENANT_A)
    check('passport_sec_send_race_after_expiry_live_one', live_after == 1, live_after)

    # --- 4. wrong-code attempts are capped; expired code burns no attempt ----------------
    verify_state, verify_prev = _setting_text(psql, database, EMAIL_VERIFY_KEY, TENANT_A)
    stop_state, stop_prev = _setting_text(psql, database, STOP_REGISTER_KEY, TENANT_A)
    verify_on = False
    reopened_stop = False
    try:
        psql(database, "INSERT INTO tenant_settings(key,value) VALUES (%s,'1'::jsonb) "
                       "ON CONFLICT (tenant_id,key) DO UPDATE SET value='1'::jsonb, "
                       "revision=tenant_settings.revision+1, updated_at=now();" % _lit(EMAIL_VERIFY_KEY),
             TENANT_A)
        verify_on = True
        check('passport_sec_email_verify_enabled', True)
    except Exception as error:  # noqa: BLE001
        check('passport_sec_email_verify_enabled', False, type(error).__name__)
    if stop_state == 'ok' and stop_prev is not None and _is_truthy(stop_prev):
        try:
            psql(database, "UPDATE tenant_settings SET value='0'::jsonb, revision=revision+1, "
                           "updated_at=now() WHERE key=%s;" % _lit(STOP_REGISTER_KEY), TENANT_A)
            reopened_stop = True
        except Exception:  # noqa: BLE001
            reopened_stop = False
    if verify_on:
        # A missing code must be refused with 422 while registration is open (a closed
        # registration answers 400 before the code is even inspected).
        probe = form(a, REGISTER_PATH, {'email': _email('probe', marker), 'password': pw})[0]
        check('passport_sec_register_open_with_verify', probe == 422, probe)

    cap_email = _email('cap', marker)
    s_cap_send = form(a, SEND_PATH, {'email': cap_email})[0]
    check('passport_sec_cap_fixture_send_ok', s_cap_send == 200, s_cap_send)
    real = _queued_code(psql, database, cap_email, TENANT_A)
    check('passport_sec_cap_fixture_code_queued', real is not None, real is not None)
    if real is not None:
        wrongs = [str((int(real) + 1 + i) % 1000000).zfill(6) for i in range(25)]
    else:
        wrongs = ['000000'] * 25
    first_five = [form(a, REGISTER_PATH, {'email': cap_email, 'password': pw, 'email_code': w})[0]
                  for w in wrongs[:5]]
    check('passport_sec_cap_first_five_rejected', first_five == [400] * 5, first_five.count(400))
    twenty = [(a, REGISTER_PATH, {'email': cap_email, 'password': pw, 'email_code': w})
              for w in wrongs[5:]]
    twenty_statuses = _race(form, twenty)
    check('passport_sec_cap_twenty_rejected', twenty_statuses.count(400) == 20,
          twenty_statuses.count(400))
    attempts = count("SELECT max(attempts) FROM email_verification_codes "
                     "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(cap_email), TENANT_A)
    check('passport_sec_cap_attempts_capped_five', attempts == 5, attempts)
    s_valid_late = form(a, REGISTER_PATH,
                        {'email': cap_email, 'password': pw, 'email_code': real or '000000'})[0]
    check('passport_sec_cap_valid_code_rejected_after_limit', s_valid_late == 400, s_valid_late)
    cap_users = count("SELECT count(*) FROM users WHERE email_normalized=%s;" % _lit(cap_email),
                      TENANT_A)
    check('passport_sec_cap_no_user_created', cap_users == 0, cap_users)

    exp_email = _email('expired', marker)
    s_exp_send = form(a, SEND_PATH, {'email': exp_email})[0]
    check('passport_sec_expired_fixture_send_ok', s_exp_send == 200, s_exp_send)
    exp_code = _queued_code(psql, database, exp_email, TENANT_A)
    try:
        psql(database, "UPDATE email_verification_codes SET expires_at=now()-interval '1 second' "
                       "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(exp_email), TENANT_A)
        check('passport_sec_expired_fixture_code_expired', True)
    except Exception as error:  # noqa: BLE001
        check('passport_sec_expired_fixture_code_expired', False, type(error).__name__)
    wrong_exp = str((int(exp_code) + 1) % 1000000).zfill(6) if exp_code else '000001'
    s_exp_wrong = form(a, REGISTER_PATH,
                       {'email': exp_email, 'password': pw, 'email_code': wrong_exp})[0]
    check('passport_sec_expired_wrong_code_rejected', s_exp_wrong == 400, s_exp_wrong)
    exp_attempts = count("SELECT max(attempts) FROM email_verification_codes "
                         "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(exp_email), TENANT_A)
    check('passport_sec_expired_wrong_code_no_attempt_counted', exp_attempts == 0, exp_attempts)

    # Restore the settings touched above to their prior value (conditional, never a blind off).
    restored = True
    try:
        if verify_state == 'ok' and verify_prev is not None:
            psql(database, "UPDATE tenant_settings SET value=%s::jsonb, revision=revision+1, "
                           "updated_at=now() WHERE key=%s;"
                 % (_lit(verify_prev), _lit(EMAIL_VERIFY_KEY)), TENANT_A)
        elif verify_state == 'ok':
            psql(database, "DELETE FROM tenant_settings WHERE key=%s;" % _lit(EMAIL_VERIFY_KEY), TENANT_A)
    except Exception:  # noqa: BLE001
        restored = False
    if reopened_stop:
        try:
            psql(database, "UPDATE tenant_settings SET value=%s::jsonb, revision=revision+1, "
                           "updated_at=now() WHERE key=%s;"
                 % (_lit(stop_prev), _lit(STOP_REGISTER_KEY)), TENANT_A)
        except Exception:  # noqa: BLE001
            restored = False
    check('passport_sec_settings_restored', restored)

    # --- 5. claim + code + outbox share one transaction ----------------------------------
    fn = 'wpsec_mail_fail_' + marker
    txfail_email = _email('txfail', marker)
    ddl = ("CREATE OR REPLACE FUNCTION %s() RETURNS trigger LANGUAGE plpgsql AS $wpsec$\n"
           "BEGIN\n"
           "  IF NEW.recipient = %s THEN\n"
           "    RAISE EXCEPTION 'wpsec_injected_mail_failure';\n"
           "  END IF;\n"
           "  RETURN NEW;\n"
           "END $wpsec$;\n"
           "CREATE TRIGGER %s BEFORE INSERT ON mail_outbox FOR EACH ROW EXECUTE FUNCTION %s();"
           % (fn, _lit(txfail_email), fn, fn))
    try:
        installed = False
        try:
            psql(database, ddl, TENANT_A)
            installed = True
            check('passport_sec_txfail_trigger_installed', True)
        except Exception as error:  # noqa: BLE001
            check('passport_sec_txfail_trigger_installed', False, type(error).__name__)
        if installed:
            try:
                s_fail = form(a, SEND_PATH, {'email': txfail_email})[0]
            except Exception:  # noqa: BLE001
                s_fail = 0
            check('passport_sec_txfail_send_503', s_fail == 503, s_fail)
            code_zero = count("SELECT count(*) FROM email_verification_codes "
                              "WHERE email_normalized=%s;" % _lit(txfail_email), TENANT_A)
            check('passport_sec_txfail_code_rolled_back', code_zero == 0, code_zero)
            live_zero = count("SELECT count(*) FROM email_verification_codes "
                              "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(txfail_email),
                              TENANT_A)
            check('passport_sec_txfail_live_code_rolled_back', live_zero == 0, live_zero)
            claim_zero = count("SELECT count(*) FROM tenant_settings WHERE key=%s;"
                               % _lit(_claim_key(txfail_email)), TENANT_A)
            check('passport_sec_txfail_claim_rolled_back', claim_zero == 0, claim_zero)
            outbox_zero = count("SELECT count(*) FROM mail_outbox WHERE recipient=%s;"
                                % _lit(txfail_email), TENANT_A)
            check('passport_sec_txfail_outbox_rolled_back', outbox_zero == 0, outbox_zero)
    finally:
        try:
            psql(database, "DROP TRIGGER IF EXISTS %s ON mail_outbox; DROP FUNCTION IF EXISTS %s();"
                 % (fn, fn), TENANT_A)
            check('passport_sec_txfail_cleanup', True)
        except Exception as error:  # noqa: BLE001
            check('passport_sec_txfail_cleanup', False, type(error).__name__)
    s_after = form(a, SEND_PATH, {'email': txfail_email})[0]
    check('passport_sec_send_after_cleanup_ok', s_after == 200, s_after)
    outbox_one = count("SELECT count(*) FROM mail_outbox "
                       "WHERE recipient=%s AND template='verify';" % _lit(txfail_email), TENANT_A)
    check('passport_sec_send_after_cleanup_outbox_single', outbox_one == 1, outbox_one)
    live_one = count("SELECT count(*) FROM email_verification_codes "
                     "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(txfail_email), TENANT_A)
    check('passport_sec_send_after_cleanup_code_live_single', live_one == 1, live_one)

    # --- 6. pre-upgrade window: a live code without a claim is still throttled -----------
    up_email = _email('upgrade', marker)
    s_up0 = form(a, SEND_PATH, {'email': up_email})[0]
    check('passport_sec_upgrade_fixture_sent', s_up0 == 200, s_up0)
    claim_up = _claim_key(up_email)
    try:
        psql(database, "DELETE FROM tenant_settings WHERE key=%s;" % _lit(claim_up), TENANT_A)
        check('passport_sec_upgrade_claim_removed', True)
    except Exception as error:  # noqa: BLE001
        check('passport_sec_upgrade_claim_removed', False, type(error).__name__)
    s_up_recent = form(a, SEND_PATH, {'email': up_email})[0]
    check('passport_sec_upgrade_recent_code_rejected', s_up_recent == 400, s_up_recent)
    claim_left = count("SELECT count(*) FROM tenant_settings WHERE key=%s;" % _lit(claim_up), TENANT_A)
    check('passport_sec_upgrade_rejection_leaves_no_claim', claim_left == 0, claim_left)
    try:
        psql(database, "UPDATE email_verification_codes SET created_at=now()-interval '61 seconds', "
                       "expires_at=now()-interval '1 second' "
                       "WHERE email_normalized=%s AND consumed_at IS NULL;" % _lit(up_email), TENANT_A)
        check('passport_sec_upgrade_code_expired_fixture', True)
    except Exception as error:  # noqa: BLE001
        check('passport_sec_upgrade_code_expired_fixture', False, type(error).__name__)
    s_up_resend = form(a, SEND_PATH, {'email': up_email})[0]
    check('passport_sec_upgrade_expired_code_send_ok', s_up_resend == 200, s_up_resend)

    # --- 7. native /api/v1/auth/register honours the same registration gates -------------
    # The native user register path must share passport.stop_register and passport.email_verify
    # (and the one-time code), so a mailbox opened through one surface is single-use for the
    # other.  One bcrypt happens on the successful 201; the wrong/missing paths must not hash.
    native_email = _email('native', marker)
    n_verify_state, n_verify_prev = _setting_text(psql, database, EMAIL_VERIFY_KEY, TENANT_A)
    n_stop_state, n_stop_prev = _setting_text(psql, database, STOP_REGISTER_KEY, TENANT_A)
    try:
        psql(database, "INSERT INTO tenant_settings(key,value) VALUES (%s,'1'::jsonb) "
                       "ON CONFLICT (tenant_id,key) DO UPDATE SET value='1'::jsonb, "
                       "revision=tenant_settings.revision+1, updated_at=now();" % _lit(EMAIL_VERIFY_KEY),
             TENANT_A)
        check('passport_sec_native_email_verify_enabled', True)
    except Exception as error:  # noqa: BLE001
        check('passport_sec_native_email_verify_enabled', False, type(error).__name__)
    s_missing = call(a, 'POST', NATIVE_REGISTER_PATH, {'email': native_email, 'password': pw})[0]
    check('passport_sec_native_register_missing_code_422', s_missing == 422, s_missing)
    users_missing = count("SELECT count(*) FROM users WHERE email_normalized=%s;"
                          % _lit(native_email), TENANT_A)
    check('passport_sec_native_register_missing_code_no_user', users_missing == 0, users_missing)
    s_wrong = call(a, 'POST', NATIVE_REGISTER_PATH,
                   {'email': native_email, 'password': pw, 'email_code': '000000'})[0]
    check('passport_sec_native_register_wrong_code_400', s_wrong == 400, s_wrong)
    users_wrong = count("SELECT count(*) FROM users WHERE email_normalized=%s;"
                        % _lit(native_email), TENANT_A)
    check('passport_sec_native_register_wrong_code_no_user', users_wrong == 0, users_wrong)

    stop_restored = True
    try:
        psql(database, "INSERT INTO tenant_settings(key,value) VALUES (%s,'1'::jsonb) "
                       "ON CONFLICT (tenant_id,key) DO UPDATE SET value='1'::jsonb, "
                       "revision=tenant_settings.revision+1, updated_at=now();" % _lit(STOP_REGISTER_KEY),
             TENANT_A)
    except Exception:  # noqa: BLE001
        stop_restored = False
    s_closed = call(a, 'POST', NATIVE_REGISTER_PATH, {'email': native_email, 'password': pw})[0]
    check('passport_sec_native_register_closed_403', s_closed == 403, s_closed)
    users_closed = count("SELECT count(*) FROM users WHERE email_normalized=%s;"
                         % _lit(native_email), TENANT_A)
    check('passport_sec_native_register_closed_no_user', users_closed == 0, users_closed)
    # Restore the original stop flag immediately so no later suite sees a closed registration.
    try:
        if n_stop_state == 'ok' and n_stop_prev is not None:
            psql(database, "UPDATE tenant_settings SET value=%s::jsonb, revision=revision+1, "
                           "updated_at=now() WHERE key=%s;"
                 % (_lit(n_stop_prev), _lit(STOP_REGISTER_KEY)), TENANT_A)
        elif n_stop_state == 'ok':
            psql(database, "DELETE FROM tenant_settings WHERE key=%s;" % _lit(STOP_REGISTER_KEY), TENANT_A)
    except Exception:  # noqa: BLE001
        stop_restored = False
    check('passport_sec_native_stop_flag_restored', stop_restored)

    s_native_send = form(a, SEND_PATH, {'email': native_email})[0]
    check('passport_sec_native_code_fixture_sent', s_native_send == 200, s_native_send)
    native_code = _queued_code(psql, database, native_email, TENANT_A)
    s_native_ok = call(a, 'POST', NATIVE_REGISTER_PATH,
                       {'email': native_email, 'password': pw,
                        'email_code': native_code or '000000'})[0]
    check('passport_sec_native_register_valid_code_201', s_native_ok == 201, s_native_ok)
    s_shared = form(a, REGISTER_PATH,
                    {'email': native_email, 'password': pw,
                     'email_code': native_code or '000000'})[0]
    check('passport_sec_native_code_shared_single_use_400', s_shared == 400, s_shared)

    verify_restored = True
    try:
        if n_verify_state == 'ok' and n_verify_prev is not None:
            psql(database, "UPDATE tenant_settings SET value=%s::jsonb, revision=revision+1, "
                           "updated_at=now() WHERE key=%s;"
                 % (_lit(n_verify_prev), _lit(EMAIL_VERIFY_KEY)), TENANT_A)
        elif n_verify_state == 'ok':
            psql(database, "DELETE FROM tenant_settings WHERE key=%s;" % _lit(EMAIL_VERIFY_KEY), TENANT_A)
    except Exception:  # noqa: BLE001
        verify_restored = False
    check('passport_sec_native_email_verify_restored', verify_restored)
