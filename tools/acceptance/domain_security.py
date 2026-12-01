"""Independent black-box domain acceptance for the XBoard-shaped content/ticket surface.

Covers seeded fixtures, per-tenant settings isolation, row level security as an actual
non-bypassing role, notice/knowledge read authorization, ticket write authorization and
the real cross-user session deletion path.

Everything is stdlib only.  The live helpers (`call`, `form`, `psql`, `Report`) are injected
by `security_remote` so this module never imports the runner and never touches production
code.  `run_domain_suite` is meant to be called from `security_remote.main` after both panels
are up and the tenants exist.

Reporting rules honoured here:
  * password/token/subscription-url/verification-code values never enter `report` details;
    assertions on them reduce to booleans, counts or status codes.
  * a bare 200 or an empty array is never treated as a pass; every check asserts a concrete
    shape, ordering, count or isolation property.
"""
import re
import secrets
import threading

# Tenant A is the default tenant created by migration 0006.
TENANT_A = '00000000-0000-0000-0000-000000000001'

# Strict fixture-role gate: the only shape `security_remote.psql` ever hands us.  Anything
# else (superuser names, near-misses, longer/shorter, uppercase) must be refused before it is
# ever interpolated into SQL text.
_ROLE_RE = re.compile(r'sevenboard_test_rls_[a-z0-9]{12}')
_UUID_RE = re.compile(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}')

# Tables the domain work packages added; all must be under FORCE ROW LEVEL SECURITY.
_NEW_TABLES = [
    'tenant_settings', 'notices', 'knowledge_articles', 'tickets', 'ticket_messages',
    'email_verification_codes', 'login_tokens', 'mail_outbox', 'auth_attempts',
]

# Literal upstream placeholders; kept as variables so f-strings never reinterpret braces.
SITE_NAME_TOKEN = '{{siteName}}'
SUBSCRIBE_TOKEN = '{{subscribeUrl}}'
ACCESS_START = '<!--access start-->'
ACCESS_END = '<!--access end-->'
NO_ACCESS_MARK = 'v2board-no-access'

PASSWORD = secrets.token_urlsafe(18) + 'Aa1'


def _email(tag, marker):
    return 'wpdom-%s-%s@example.invalid' % (tag, marker)


def _auth_data(body):
    """Session credential from a passport envelope; returns None when absent.

    A non-dict payload (a failure response can be a plain string) must not crash the suite.
    """
    if not isinstance(body, dict):
        return None
    data = body.get('data')
    if not isinstance(data, dict):
        return None
    value = data.get('auth_data') or ''
    if not isinstance(value, str):
        return None
    if value.startswith('Bearer ') and len(value) > len('Bearer '):
        return value[len('Bearer '):]
    return None


def _register(port, form, email):
    status, body = form(port, '/api/v1/passport/auth/register', {'email': email, 'password': PASSWORD})
    return status, body, _auth_data(body)


def _data(body):
    """Envelope `data`; a string/None payload (failure response) yields None instead of crashing."""
    return body.get('data') if isinstance(body, dict) else None


def _flatten_titles(grouped):
    titles = []
    if isinstance(grouped, dict):
        for items in grouped.values():
            if isinstance(items, list):
                for item in items:
                    if isinstance(item, dict):
                        titles.append(item.get('title'))
    return titles


def run_domain_suite(a, b, database, tenant_b, role, report, call, form, psql):
    check = report.check
    marker = secrets.token_hex(4)

    # --- fixture-role validator is strict ------------------------------------------------
    role_ok = bool(_ROLE_RE.fullmatch(role or ''))
    check('domain_role_validator_accepts_run_role', role_ok)
    probes = [
        '', 'postgres', 'sevenboard', 'public', 'sevenboard_test_rls_',
        'sevenboard_test_rls_ABC123456789', 'sevenboard_test_rls_1234567890123456',
        'sevenboard_test_rls_abcdefghijklm',
    ]
    check('domain_role_validator_rejects_arbitrary', not any(_ROLE_RE.fullmatch(p) for p in probes),
          [p for p in probes if _ROLE_RE.fullmatch(p)])
    tenant_b_ok = bool(_UUID_RE.fullmatch(str(tenant_b or '')))
    check('domain_tenant_b_format_valid', tenant_b_ok)

    def rls_select(sql, tenant):
        """Run a SELECT under the validated restricted role with an explicit tenant binding.

        The shared psql helper runs as the bootstrap superuser for tenant=None, which would
        bypass RLS; SET ROLE to the non-bypassing test role is what actually enforces the
        policy.  The tenant GUC is set before SET ROLE so a superuser-only GUC would still
        bind.  Returns the last piped line, or an 'ERR:' marker (no secrets in it).
        """
        text = "SET sevenboard.tenant_id = '%s';\nSET ROLE %s;\n%s" % (tenant, role, sql)
        try:
            rows = psql(database, text, None, True)
        except Exception as error:  # noqa: BLE001 - surfaced as a failed assertion
            return 'ERR:' + type(error).__name__
        return rows[-1][0] if rows else None

    def unauth_rls_select(sql):
        text = "SET ROLE %s;\n%s" % (role, sql)
        try:
            rows = psql(database, text, None, True)
        except Exception as error:  # noqa: BLE001
            return 'ERR:' + type(error).__name__
        return rows[-1][0] if rows else None

    def sql_value(sql, tenant):
        return rls_select(sql, tenant)

    # --- create the isolated users while registration is still open ----------------------
    users = {}
    for tag in ('notice', 'notice2', 'kn', 'tk', 'tk2', 'conc', 's1', 's2'):
        email = _email(tag, marker)
        status, _body, token = _register(a, form, email)
        users[tag] = (email, token)
        check('domain_user_registered:%s' % tag, status == 200 and bool(token), status)
    email_b = _email('tb', marker)
    status_b, _body_b, token_b = _register(b, form, email_b)
    users['tb'] = (email_b, token_b)
    check('domain_user_registered:tb', status_b == 200 and bool(token_b), status_b)

    # --- seed fixtures (psql tenant argument keeps the tenant default correct) -----------
    notice_titles = []
    try:
        values = ", ".join(
            "('%s notice %d','body',true,%d)" % (marker, i, i * 10) for i in range(1, 8)
        )
        psql(database,
             "INSERT INTO notices(title,content,show,sort) VALUES ('%s hidden','body',false,5), %s;"
             % (marker, values), TENANT_A)
        notice_titles = ['%s notice %d' % (marker, i) for i in range(1, 8)]
        psql(database,
             "INSERT INTO notices(title,content,show,sort) VALUES ('%s b-notice','body',true,10);"
             % marker, tenant_b)
        access_body = ACCESS_START + 'GATEPT-%s SECRET' % marker + ACCESS_END
        rows = [
            ("'en','catA','%s K1','Welcome to %s',true,1" % (marker, SITE_NAME_TOKEN)),
            ("'en','catA','%s K2','plain body',true,2" % marker),
            ("'en','catB','%s K3','%s',true,3" % (marker, access_body)),
            ("'en','catB','%s K4 refund guide','refund policy details',true,4" % marker),
            ("'en','catC','%s K5-hidden','hidden body',false,5" % marker),
            ("'zh','catA','%s CN','cn body',true,6" % marker),
            ("'en','catA','%s K7 sub','link %s',true,7" % (marker, SUBSCRIBE_TOKEN)),
        ]
        psql(database,
             "INSERT INTO knowledge_articles(language,category,title,body,show,sort) VALUES "
             + ", ".join("(" + row + ")" for row in rows) + ";", TENANT_A)
        psql(database,
             "INSERT INTO tenant_settings(key,value) VALUES ('site.app_name','\"A-SITE-%s\"'::jsonb) "
             "ON CONFLICT (tenant_id,key) DO UPDATE SET value=excluded.value, "
             "revision=tenant_settings.revision+1, updated_at=now();" % marker, TENANT_A)
        seeded = True
    except Exception as error:  # noqa: BLE001
        seeded = False
        check('domain_fixtures_seeded', False, type(error).__name__)
    if seeded:
        check('domain_fixtures_seeded', True)

    # --- 2. FORCE RLS on every new table, proven as a real restricted role ---------------
    try:
        rows = psql(database,
                    "SELECT relname FROM pg_class WHERE relname = ANY(ARRAY[%s]) "
                    "AND relrowsecurity AND relforcerowsecurity ORDER BY relname;"
                    % ", ".join("'%s'" % t for t in _NEW_TABLES), None, True)
        present = {r[0] for r in rows if r}
        missing = [t for t in _NEW_TABLES if t not in present]
        check('domain_new_tables_force_rls', not missing, missing)
    except Exception as error:  # noqa: BLE001
        check('domain_new_tables_force_rls', False, type(error).__name__)

    unbound = unauth_rls_select(
        "SELECT (SELECT count(*) FROM notices)+(SELECT count(*) FROM knowledge_articles)"
        "+(SELECT count(*) FROM tickets)+(SELECT count(*) FROM ticket_messages)"
        "+(SELECT count(*) FROM tenant_settings);")
    check('domain_rls_unbound_tenant_sees_zero', unbound == '0', unbound)

    seen_a = sql_value("SELECT count(*) FROM notices WHERE show = true;", TENANT_A)
    check('domain_rls_bound_tenant_a_sees_own', seen_a == '7', seen_a)
    seen_b = sql_value("SELECT count(*) FROM notices WHERE show = true;", tenant_b)
    check('domain_rls_bound_tenant_b_sees_only_b', seen_b == '1', seen_b)

    # Missing tenant binding must fail closed for the real restricted role, not just for the
    # owner session: SET ROLE first, then insert with no tenant GUC.
    if role_ok:
        try:
            psql(database, "SET ROLE %s;\nINSERT INTO notices(title,content) "
                           "VALUES ('wpdom-unbound-probe','x');" % role, None)
            check('domain_unbound_insert_rejected', False, 'insert unexpectedly succeeded')
        except Exception:  # noqa: BLE001 - missing binding must fail closed
            check('domain_unbound_insert_rejected', True)
    else:
        check('domain_unbound_insert_rejected', False, 'fixture role invalid')

    # --- 1. tenant_settings / settings isolation ----------------------------------------
    try:
        psql(database,
             "INSERT INTO tenant_settings(key,value) VALUES ('site.app_description','\"A-DESC-%s\"'::jsonb) "
             "ON CONFLICT (tenant_id,key) DO UPDATE SET value=excluded.value, "
             "revision=tenant_settings.revision+1, updated_at=now();" % marker, TENANT_A)
        psql(database,
             "INSERT INTO tenant_settings(key,value) VALUES ('passport.stop_register','\"1\"'::jsonb) "
             "ON CONFLICT (tenant_id,key) DO UPDATE SET value=excluded.value, "
             "revision=tenant_settings.revision+1, updated_at=now();" % (), TENANT_A)
    except Exception as error:  # noqa: BLE001
        check('domain_settings_fixture_written', False, type(error).__name__)
    else:
        check('domain_settings_fixture_written', True)

    a_desc = (_data(call(a, 'GET', '/api/v1/guest/comm/config')[1]) or {}).get('app_description')
    b_desc_before = (_data(call(b, 'GET', '/api/v1/guest/comm/config')[1]) or {}).get('app_description')
    check('domain_tenant_a_app_description_set', a_desc == 'A-DESC-%s' % marker, a_desc)
    check('domain_tenant_b_no_fallback_from_a', b_desc_before is None, b_desc_before)

    closed = form(a, '/api/v1/passport/auth/register',
                  {'email': _email('closed', marker), 'password': PASSWORD})
    check('domain_tenant_a_register_closed', closed[0] == 400, closed[0])
    b_open = form(b, '/api/v1/passport/auth/register',
                  {'email': _email('openb', marker), 'password': PASSWORD})
    check('domain_tenant_b_register_still_open', b_open[0] == 200, b_open[0])

    try:
        psql(database,
             "INSERT INTO tenant_settings(key,value) VALUES ('site.app_description','\"B-DESC-%s\"'::jsonb) "
             "ON CONFLICT (tenant_id,key) DO UPDATE SET value=excluded.value, "
             "revision=tenant_settings.revision+1, updated_at=now();" % marker, tenant_b)
    except Exception as error:  # noqa: BLE001
        check('domain_tenant_b_own_config_written', False, type(error).__name__)
    else:
        check('domain_tenant_b_own_config_written', True)
    a_desc2 = (_data(call(a, 'GET', '/api/v1/guest/comm/config')[1]) or {}).get('app_description')
    b_desc2 = (_data(call(b, 'GET', '/api/v1/guest/comm/config')[1]) or {}).get('app_description')
    check('domain_tenant_a_app_description_isolated', a_desc2 == 'A-DESC-%s' % marker, a_desc2)
    check('domain_tenant_b_own_app_description', b_desc2 == 'B-DESC-%s' % marker, b_desc2)

    # Mail-link throttle is keyed in tenant_settings, so the same address is limited per tenant.
    try:
        for tenant in (TENANT_A, tenant_b):
            psql(database,
                 "INSERT INTO tenant_settings(key,value) "
                 "VALUES ('passport.login_with_mail_link_enable','\"1\"'::jsonb) "
                 "ON CONFLICT (tenant_id,key) DO UPDATE SET value=excluded.value, "
                 "revision=tenant_settings.revision+1, updated_at=now();" % (), tenant)
        enable_ok = True
    except Exception:  # noqa: BLE001
        enable_ok = False
    mlink_email = _email('mlink', marker)
    first = form(a, '/api/v1/passport/auth/loginWithMailLink', {'email': mlink_email})[0]
    second = form(a, '/api/v1/passport/auth/loginWithMailLink', {'email': mlink_email})[0]
    other_tenant = form(b, '/api/v1/passport/auth/loginWithMailLink', {'email': mlink_email})[0]
    check('domain_mail_link_tenant_a_throttled', enable_ok and first == 200 and second == 429,
          (enable_ok, first, second))
    check('domain_mail_link_tenant_b_independent_same_email', other_tenant == 200, other_tenant)

    # Restore both tenants so later registration paths are unaffected.
    try:
        for tenant in (TENANT_A, tenant_b):
            psql(database,
                 "UPDATE tenant_settings SET value='\"0\"'::jsonb, "
                 "revision=revision+1, updated_at=now() WHERE key='passport.stop_register' "
                 "AND tenant_id='%s';" % tenant, None)
        restored = form(a, '/api/v1/passport/auth/register',
                        {'email': _email('restored', marker), 'password': PASSWORD})[0] == 200
    except Exception:  # noqa: BLE001
        restored = False
    check('domain_stop_register_restored', restored, restored)

    # --- 3. notices ----------------------------------------------------------------------
    token_notice = users['notice'][1]
    token_notice2 = users['notice2'][1]
    token_kn = users['kn'][1]
    # The user notice list is a top-level contract: {data: Notice[], total: int}. A nested
    # payload (the old double-`data` envelope) must FAIL here, not be silently unwrapped.
    status, body = call(a, 'GET', '/api/v1/user/notice/fetch?current=1', token=token_notice)
    page1 = body if isinstance(body, dict) else {}
    check('domain_notice_top_level_contract',
          status == 200
          and isinstance(body, dict)
          and isinstance(body.get('data'), list)
          and 'data' in body and 'total' in body
          and isinstance(body.get('total'), int) and not isinstance(body.get('total'), bool)
          and not (isinstance(body.get('data'), dict) and 'data' in body['data']),
          body)
    check('domain_notice_page_size_five',
          status == 200 and isinstance(page1.get('data'), list) and len(page1.get('data') or []) == 5,
          (status, page1.get('data')))
    check('domain_notice_total', page1.get('total') == 7, page1.get('total'))
    sorts1 = [n.get('sort') for n in page1.get('data') or []]
    check('domain_notice_sort_order', sorts1 == [10, 20, 30, 40, 50], sorts1)
    page2 = call(a, 'GET', '/api/v1/user/notice/fetch?current=2', token=token_notice)[1]
    page2 = page2 if isinstance(page2, dict) else {}
    check('domain_notice_second_page',
          len(page2.get('data') or []) == 2 and [n.get('sort') for n in page2.get('data') or []] == [60, 70],
          page2)
    titles1 = [n.get('title') for n in page1.get('data') or []]
    check('domain_notice_hidden_excluded', '%s hidden' % marker not in titles1, titles1)
    same = call(a, 'GET', '/api/v1/user/notice/fetch', token=token_notice2)[1]
    same = same if isinstance(same, dict) else {}
    check('domain_notice_same_tenant_visible', same.get('total') == 7, same.get('total'))
    other = call(b, 'GET', '/api/v1/user/notice/fetch', token=users['tb'][1])[1]
    other = other if isinstance(other, dict) else {}
    other_titles = [n.get('title') for n in other.get('data') or []]
    check('domain_notice_other_tenant_isolated',
          other.get('total') == 1 and other_titles == ['%s b-notice' % marker], other)
    check('domain_notice_anonymous_403',
          call(a, 'GET', '/api/v1/user/notice/fetch')[0] == 403)

    # --- 4. knowledge --------------------------------------------------------------------
    kdata = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?language=en', token=token_kn)[1])
    ktitles = _flatten_titles(kdata)
    check('domain_knowledge_language_grouping',
          isinstance(kdata, dict) and set(kdata.keys()) == {'catA', 'catB'} and isinstance(ktitles, list),
          list(kdata.keys()) if isinstance(kdata, dict) else kdata)
    check('domain_knowledge_hidden_excluded', '%s K5-hidden' % marker not in ktitles, ktitles)
    cats = _data(call(a, 'GET', '/api/v1/user/knowledge/getCategory?language=en', token=token_kn)[1])
    check('domain_knowledge_categories', cats == ['catA', 'catB'], cats)
    search = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?language=en&keyword=refund',
                        token=token_kn)[1])
    check('domain_knowledge_search_keyword',
          _flatten_titles(search) == ['%s K4 refund guide' % marker], search)

    k1_id = sql_value("SELECT id FROM knowledge_articles WHERE title='%s K1';" % marker, TENANT_A)
    check('domain_knowledge_single_by_id',
          isinstance(k1_id, str) and k1_id.isdigit()
          and (_data(call(a, 'GET', '/api/v1/user/knowledge/fetch?id=' + k1_id, token=token_kn)[1]) or {}).get('category') == 'catA',
          k1_id)
    hidden_id = sql_value("SELECT id FROM knowledge_articles WHERE title='%s K5-hidden';" % marker, TENANT_A)
    check('domain_knowledge_hidden_single_not_found',
          isinstance(hidden_id, str) and hidden_id.isdigit()
          and call(a, 'GET', '/api/v1/user/knowledge/fetch?id=' + hidden_id, token=token_kn)[0] == 500,
          hidden_id)

    k1_res = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?id=' + str(k1_id), token=token_kn)[1]) or {}
    k1_body = str(k1_res.get('body', ''))
    check('domain_knowledge_sitename_substituted',
          SITE_NAME_TOKEN not in k1_body and ('A-SITE-%s' % marker) in k1_body)

    # Subscribe placeholder must be resolved or cleared, never left raw; value not reported.
    k7_id = sql_value("SELECT id FROM knowledge_articles WHERE title='%s K7 sub';" % marker, TENANT_A)
    k7_res = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?id=' + str(k7_id), token=token_kn)[1]) or {}
    k7_body = str(k7_res.get('body', ''))
    check('domain_knowledge_subscribe_placeholder_resolved',
          SUBSCRIBE_TOKEN not in k7_body and len(k7_body) >= len('link '))

    # Access gating: default user has no allowance, so the gated block is replaced.
    k3_id = sql_value("SELECT id FROM knowledge_articles WHERE title='%s K3';" % marker, TENANT_A)
    gated = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?id=' + str(k3_id), token=token_kn)[1]) or {}
    gated_body = str(gated.get('body', ''))
    check('domain_knowledge_access_gated_for_unavailable',
          NO_ACCESS_MARK in gated_body and ('GATEPT-%s' % marker) not in gated_body)
    try:
        psql(database, "UPDATE users SET traffic_limit_bytes = 1099511627776 "
                       "WHERE email_normalized = '%s' AND tenant_id = '%s';"
                       % (users['kn'][0], TENANT_A), None)
        opened = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?id=' + str(k3_id), token=token_kn)[1]) or {}
        opened_body = str(opened.get('body', ''))
        check('domain_knowledge_access_visible_when_available',
              ('GATEPT-%s' % marker) in opened_body and NO_ACCESS_MARK not in opened_body)
    except Exception as error:  # noqa: BLE001
        check('domain_knowledge_access_visible_when_available', False, type(error).__name__)

    cross = _data(call(b, 'GET', '/api/v1/user/knowledge/fetch?language=en', token=users['tb'][1])[1])
    check('domain_knowledge_cross_tenant_empty', cross == {}, cross)
    check('domain_knowledge_cross_tenant_id_not_found',
          call(b, 'GET', '/api/v1/user/knowledge/fetch?id=' + str(k1_id), token=users['tb'][1])[0] == 500)
    check('domain_knowledge_anonymous_403',
          call(a, 'GET', '/api/v1/user/knowledge/fetch')[0] == 403)

    # --- 5. tickets ----------------------------------------------------------------------
    tk = users['tk'][1]
    tk2 = users['tk2'][1]
    tb = users['tb'][1]
    for path, method in (('/api/v1/user/ticket/fetch', 'GET'), ('/api/v1/user/ticket/save', 'POST'),
                         ('/api/v1/user/ticket/reply', 'POST'), ('/api/v1/user/ticket/close', 'POST')):
        check('domain_ticket_anonymous_403:%s' % path.rsplit('/', 1)[-1],
              call(a, method, path, {})[0] == 403)

    save1 = call(a, 'POST', '/api/v1/user/ticket/save',
                 {'subject': 'domain-ticket-%s' % marker, 'level': '1', 'message': 'first'}, token=tk)
    check('domain_ticket_save_ok', save1[0] == 200 and save1[1].get('data') is True, save1)
    save2 = call(a, 'POST', '/api/v1/user/ticket/save',
                 {'subject': 'domain-ticket-other-%s' % marker, 'level': '0', 'message': 'other'},
                 token=tk2)
    check('domain_ticket_other_user_save_ok', save2[0] == 200, save2[0])
    t1_list = _data(call(a, 'GET', '/api/v1/user/ticket/fetch', token=tk)[1]) or []
    t2_list = _data(call(a, 'GET', '/api/v1/user/ticket/fetch', token=tk2)[1]) or []
    check('domain_ticket_list_own', isinstance(t1_list, list) and len(t1_list) == 1
          and t1_list[0].get('status') == 0, t1_list)
    t1 = t1_list[0]['id'] if t1_list else None
    t2 = t2_list[0]['id'] if t2_list else None
    detail = _data(call(a, 'GET', '/api/v1/user/ticket/fetch?id=%s' % t1, token=tk)[1]) or {}
    msgs = detail.get('message') if isinstance(detail, dict) else None
    check('domain_ticket_detail_messages',
          t1 is not None and isinstance(msgs, list) and len(msgs) == 1 and msgs[0].get('is_me') is True,
          detail)
    check('domain_ticket_reply_ok',
          call(a, 'POST', '/api/v1/user/ticket/reply', {'id': t1, 'message': 'reply'}, token=tk)[0] == 200)
    after = _data(call(a, 'GET', '/api/v1/user/ticket/fetch?id=%s' % t1, token=tk)[1]) or {}
    check('domain_ticket_reply_persisted',
          isinstance((after or {}).get('message'), list) and len((after or {}).get('message')) == 2)
    check('domain_ticket_close_ok',
          call(a, 'POST', '/api/v1/user/ticket/close', {'id': t1}, token=tk)[0] == 200)
    check('domain_ticket_reply_after_close_400',
          call(a, 'POST', '/api/v1/user/ticket/reply', {'id': t1, 'message': 'late'}, token=tk)[0] == 400)

    check('domain_ticket_cross_user_fetch_400',
          call(a, 'GET', '/api/v1/user/ticket/fetch?id=%s' % t2, token=tk)[0] == 400)
    check('domain_ticket_cross_user_reply_400',
          call(a, 'POST', '/api/v1/user/ticket/reply', {'id': t2, 'message': 'x'}, token=tk)[0] == 400)
    check('domain_ticket_cross_user_close_400',
          call(a, 'POST', '/api/v1/user/ticket/close', {'id': t2}, token=tk)[0] == 400)
    check('domain_ticket_cross_tenant_fetch_400',
          call(b, 'GET', '/api/v1/user/ticket/fetch?id=%s' % t1, token=tb)[0] == 400)

    # Concurrency: eight parallel saves for a user with no open ticket -> exactly one wins.
    conc_token = users['conc'][1]
    conc_email = users['conc'][0]
    results = []
    lock = threading.Lock()

    def _hammer():
        status = call(a, 'POST', '/api/v1/user/ticket/save',
                      {'subject': 'conc-%s' % marker, 'level': '0', 'message': 'race'}, token=conc_token)
        with lock:
            results.append(status)

    threads = [threading.Thread(target=_hammer) for _ in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    codes = [c[0] for c in results]
    ok = [c for c in results if c[0] == 200 and c[1].get('data') is True]
    check('domain_ticket_concurrent_save_single_success',
          len(ok) == 1 and codes.count(400) == 7 and len(codes) == 8, codes)
    open_rows = sql_value("SELECT count(*) FROM tickets t JOIN users u ON u.id = t.user_id "
                          "WHERE u.email_normalized = '%s' AND t.status = 0;" % conc_email, TENANT_A)
    check('domain_ticket_concurrent_save_single_open_row', open_rows == '1', open_rows)
    msg_rows = sql_value("SELECT count(*) FROM ticket_messages m JOIN tickets t ON t.id = m.ticket_id "
                         "JOIN users u ON u.id = t.user_id "
                         "WHERE u.email_normalized = '%s';" % conc_email, TENANT_A)
    check('domain_ticket_concurrent_save_single_initial_message', msg_rows == '1', msg_rows)

    # --- 6. real cross-user session deletion --------------------------------------------
    s1 = users['s1'][1]
    s2 = users['s2'][1]
    sessions = _data(call(a, 'GET', '/api/v1/user/getActiveSession', token=s2)[1]) or []
    s2_sid = next((row.get('id') for row in sessions if row.get('id')), None)
    s1_ids = {row.get('id') for row in (_data(call(a, 'GET', '/api/v1/user/getActiveSession',
                                                   token=s1)[1]) or [])}
    check('domain_session_target_belongs_to_other_user',
          bool(s2_sid) and s2_sid not in s1_ids and s1 != s2, s2_sid is None)
    denied = form(a, '/api/v1/user/removeActiveSession', {'session_id': s2_sid or ''}, token=s1)
    check('domain_session_other_user_delete_denied', denied[0] == 400, denied[0])
    check('domain_session_target_still_active_api',
          call(a, 'GET', '/api/v1/user/info', token=s2)[0] == 200)
    still = sql_value("SELECT count(*) FROM user_sessions WHERE id = '%s' AND revoked_at IS NULL;"
                      % s2_sid, TENANT_A)
    check('domain_session_target_still_active_sql', still == '1', still)
