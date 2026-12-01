"""Independent black-box acceptance for the XBoard-shaped admin surface.

Covers gate-path routing, admin session/role authorization (exact-array matches),
cross-tenant and cross-surface denial, notice/knowledge CRUD plus audit rows, the ticket
admin reply/close lifecycle (including the user wait-flag hand-off), a full-transaction
sort rollback and an admin reply/close race.

Standard library only.  Live helpers (`call`, `form`, `psql`, `Report`) are injected by
`security_remote`; this module never imports the runner and never touches production code.

The admin base path is a routing secret: panel A uses `gate-a` and panel B uses `gate-b`.
Both may be overridden through `SEVENBOARD_ADMIN_PATH` / `SEVENBOARD_ADMIN_PATH_B` (read at
import) or by assigning `admin_security.ADMIN_PATH_A` / `ADMIN_PATH_B` before calling.

Reporting rules: no credential, session token, message text or content body is written to a
report detail; assertions reduce to booleans, counts and status codes.  A bare 200 or an empty
list is never treated as a pass.
"""
import hashlib
import json
import os
import re
import secrets
import threading
import uuid

# Panel A gate path and panel B gate path.
ADMIN_PATH_A = os.environ.get('SEVENBOARD_ADMIN_PATH', 'gate-a')
ADMIN_PATH_B = os.environ.get('SEVENBOARD_ADMIN_PATH_B', 'gate-b')

DEFAULT_TENANT = '00000000-0000-0000-0000-000000000001'
_UUID_RE = re.compile(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}')
SITE_NAME_TOKEN = '{{siteName}}'

PASSWORD = secrets.token_urlsafe(18) + 'Aa1'

NOTICE_ACTIONS = ('notice.create', 'notice.update', 'notice.show', 'notice.sort', 'notice.drop')
KNOWLEDGE_ACTIONS = ('knowledge.create', 'knowledge.show', 'knowledge.drop')


def _email(tag, marker):
    return 'wpadm-%s-%s@example.invalid' % (tag, marker)


def _auth_data(body):
    """Session credential from a passport envelope; None for any non-dict/oddly shaped body."""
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


def _data(body):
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


def _scalar(rows):
    return rows[-1][0] if rows else None


def _ok_true(response):
    return (response[0] == 200 and isinstance(response[1], dict)
            and response[1].get('data') is True)


def run_admin_suite(a, b, database, tenant_b, report, call, form, psql):
    check = report.check
    marker = secrets.token_hex(4)
    path_a, path_b = ADMIN_PATH_A, ADMIN_PATH_B
    body_secret = 'BODYSECRET-' + marker
    msg_secret = 'MSGSECRET-' + marker
    raw_secret = 'RAWSECRET-' + marker

    def url_a(endpoint):
        return '/api/v2/%s/%s' % (path_a, endpoint)

    def url_b(endpoint):
        return '/api/v2/%s/%s' % (path_b, endpoint)

    check('admin_tenant_b_format_valid', bool(_UUID_RE.fullmatch(str(tenant_b or ''))))

    # --- fixtures: admin users + sessions through psql (tenant bound, RLS role enforces) ---
    def insert_admin(tenant, tag, roles, active=True):
        email = _email(tag, marker)
        roles_json = json.dumps(roles)
        sql = ("INSERT INTO admin_users(email,email_normalized,password_hash,roles,is_active) "
               "VALUES ('%s','%s','!','%s'::jsonb,%s) RETURNING id;"
               % (email, email, roles_json, 'true' if active else 'false'))
        return _scalar(psql(database, sql, tenant, True)), email

    def insert_session(tenant, admin_id, token):
        digest = hashlib.sha256(token.encode('utf-8')).hexdigest()
        # admin_sessions.id is uuid PRIMARY KEY with no DEFAULT (migration 0001), unlike
        # admin_users.id which is an identity column; the id must be supplied explicitly.
        sql = ("INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at,user_agent) "
               "VALUES ('%s', %s, decode('%s','hex'), now() + interval '30 days', "
               "'wp-admin-suite') RETURNING id;" % (uuid.uuid4(), admin_id, digest))
        psql(database, sql, tenant, True)

    # Pre-bind every fixture handle so a failed fixture set reports FAIL and returns
    # safely instead of raising UnboundLocalError on a later reference.
    b_owner_id = None
    b_owner_token = ''
    admins = {}
    fixtures_ok = True
    try:
        for tag, roles in (('owner', ['owner']), ('content', ['content.manage']),
                           ('tickets', ['tickets.manage']), ('empty', []), ('string', 'owner')):
            admin_id, email = insert_admin(DEFAULT_TENANT, tag, roles)
            token = secrets.token_hex(32)
            insert_session(DEFAULT_TENANT, admin_id, token)
            admins[tag] = {'id': admin_id, 'email': email, 'token': token}
        b_owner_id, _b_owner_email = insert_admin(tenant_b, 'tbowner', ['owner'])
        b_owner_token = secrets.token_hex(32)
        insert_session(tenant_b, b_owner_id, b_owner_token)
    except Exception as error:  # noqa: BLE001
        fixtures_ok = False
        check('admin_fixtures_created', False, type(error).__name__)
    if fixtures_ok:
        check('admin_fixtures_created',
              all(v.get('id') and v.get('token') for v in admins.values()) and bool(b_owner_token))
    owner = admins.get('owner', {}).get('token', '')
    content = admins.get('content', {}).get('token', '')
    tickets = admins.get('tickets', {}).get('token', '')
    empty = admins.get('empty', {}).get('token', '')
    string_roles = admins.get('string', {}).get('token', '')
    owner_id = admins.get('owner', {}).get('id')
    content_id = admins.get('content', {}).get('id')

    # --- create regular users while registration is open ---------------------------------
    def register(tag):
        email = _email(tag, marker)
        status, body = form(a, '/api/v1/passport/auth/register',
                            {'email': email, 'password': PASSWORD})
        return email, _auth_data(body), status

    user_email, user_token, user_status = register('user')
    check('admin_user_registered', user_status == 200 and bool(user_token), user_status)

    def user_notice_titles(token, pages=8):
        titles = []
        for current in range(1, pages + 1):
            # user notice list is top-level {data: [...], total}: read body directly, no
            # _data() unwrap (an abnormal shape yields no items, failing assertions - not a pass).
            body = call(a, 'GET', '/api/v1/user/notice/fetch?current=%d' % current,
                        token=token)[1]
            raw = body.get('data') if isinstance(body, dict) else None
            items = raw if isinstance(raw, list) else []
            if not items:
                break
            titles += [item.get('title') for item in items]
        return titles

    def user_knowledge_titles(language):
        grouped = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?language=' + language,
                             token=user_token)[1])
        return _flatten_titles(grouped)

    def admin_notice_list():
        return _data(call(a, 'GET', url_a('notice/fetch'), token=owner)[1]) or []

    # --- access control ------------------------------------------------------------------
    check('admin_correct_path_anonymous_403',
          call(a, 'GET', url_a('notice/fetch'))[0] == 403)
    check('admin_user_session_cannot_masquerade',
          call(a, 'GET', url_a('notice/fetch'), token=user_token)[0] == 403)
    check('admin_valid_token_on_correct_path',
          call(a, 'GET', url_a('notice/fetch'), token=owner)[0] == 200)
    check('admin_secure_path_wrong_404',
          call(a, 'GET', '/api/v2/no-such-admin-path/notice/fetch', token=owner)[0] == 404)
    check('admin_other_gate_path_404',
          call(a, 'GET', url_b('notice/fetch'), token=owner)[0] == 404)
    check('admin_cross_tenant_token_403',
          call(b, 'GET', url_b('notice/fetch'), token=owner)[0] == 403)
    check('admin_b_own_token_ok',
          call(b, 'GET', url_b('notice/fetch'), token=b_owner_token)[0] == 200)

    check('admin_content_manage_allows_content',
          call(a, 'GET', url_a('notice/fetch'), token=content)[0] == 200)
    check('admin_content_manage_denied_tickets',
          call(a, 'GET', url_a('ticket/fetch'), token=content)[0] == 403)
    check('admin_tickets_manage_allows_tickets',
          call(a, 'GET', url_a('ticket/fetch'), token=tickets)[0] == 200)
    check('admin_tickets_manage_denied_content',
          call(a, 'GET', url_a('notice/fetch'), token=tickets)[0] == 403)
    check('admin_empty_roles_denied_both',
          call(a, 'GET', url_a('notice/fetch'), token=empty)[0] == 403
          and call(a, 'GET', url_a('ticket/fetch'), token=empty)[0] == 403)
    check('admin_non_array_roles_denied',
          call(a, 'GET', url_a('notice/fetch'), token=string_roles)[0] == 403
          and call(a, 'GET', url_a('ticket/fetch'), token=string_roles)[0] == 403)
    check('admin_owner_allows_both',
          call(a, 'GET', url_a('notice/fetch'), token=owner)[0] == 200
          and call(a, 'GET', url_a('ticket/fetch'), token=owner)[0] == 200)

    # --- notices: create / update / show / sort / drop, observed through the user API -----
    create = call(a, 'POST', url_a('notice/save'),
                  {'title': '%s N1' % marker, 'content': body_secret, 'show': '1'}, token=owner)
    check('admin_notice_create_ok', _ok_true(create), create[0])
    n1 = next((item.get('id') for item in admin_notice_list()
               if item.get('title') == '%s N1' % marker), None)
    check('admin_notice_create_visible_to_user',
          n1 is not None and ('%s N1' % marker) in user_notice_titles(user_token), n1)

    update = call(a, 'POST', url_a('notice/update'),
                  {'id': n1, 'title': '%s N1v2' % marker, 'content': body_secret}, token=owner)
    check('admin_notice_update_ok', _ok_true(update), update[0])
    titles_after_update = user_notice_titles(user_token)
    check('admin_notice_update_visible_to_user',
          ('%s N1v2' % marker) in titles_after_update
          and ('%s N1' % marker) not in titles_after_update)

    check('admin_notice_show_toggle_off',
          _ok_true(call(a, 'POST', url_a('notice/show'), {'id': n1}, token=owner))
          and ('%s N1v2' % marker) not in user_notice_titles(user_token))
    check('admin_notice_show_toggle_on',
          _ok_true(call(a, 'POST', url_a('notice/show'), {'id': n1}, token=owner))
          and ('%s N1v2' % marker) in user_notice_titles(user_token))

    call(a, 'POST', url_a('notice/save'),
         {'title': '%s N2' % marker, 'content': body_secret, 'show': '1'}, token=owner)
    n2 = next((item.get('id') for item in admin_notice_list()
               if item.get('title') == '%s N2' % marker), None)
    sort_ok = call(a, 'POST', url_a('notice/sort'), {'ids': [n2, n1]}, token=owner)
    by_id = {item.get('id'): item for item in admin_notice_list()}
    check('admin_notice_sort_ok',
          _ok_true(sort_ok) and by_id.get(n2, {}).get('sort') == 1
          and by_id.get(n1, {}).get('sort') == 2, (sort_ok[0], by_id.get(n2, {}).get('sort')))

    # Full-transaction rollback: the second id belongs to another tenant, so nothing changes.
    call(a, 'POST', url_a('notice/save'),
         {'title': '%s N3' % marker, 'content': body_secret, 'show': '1'}, token=owner)
    n3 = next((item.get('id') for item in admin_notice_list()
               if item.get('title') == '%s N3' % marker), None)
    foreign_id = None
    try:
        psql(database, "INSERT INTO notices(title,content,show,sort) "
                       "VALUES ('%s foreign','x',true,0);" % marker, tenant_b)
        foreign_id = _scalar(psql(database, "SELECT id FROM notices WHERE title='%s foreign';" % marker,
                                  tenant_b, True))
    except Exception as error:  # noqa: BLE001
        check('admin_foreign_fixture_created', False, type(error).__name__)
    if foreign_id:
        check('admin_foreign_fixture_created', True)
    if foreign_id is not None and n3 is not None:
        sort_audits_before = _scalar(psql(database,
            "SELECT count(*) FROM audit_events WHERE action='notice.sort';", DEFAULT_TENANT, True))
        rolled = call(a, 'POST', url_a('notice/sort'), {'ids': [n3, foreign_id]}, token=owner)
        n3_sort_after = _scalar(psql(database, "SELECT sort FROM notices WHERE id=%s;" % n3,
                                     DEFAULT_TENANT, True))
        sort_audits_after = _scalar(psql(database,
            "SELECT count(*) FROM audit_events WHERE action='notice.sort';", DEFAULT_TENANT, True))
        check('admin_sort_foreign_id_rejected', rolled[0] == 400, rolled[0])
        check('admin_sort_full_rollback_no_partial_write',
              n3_sort_after == '0' and sort_audits_after == sort_audits_before,
              (n3_sort_after, sort_audits_before, sort_audits_after))
    else:
        check('admin_sort_foreign_id_rejected', False, 'fixture missing')
        check('admin_sort_full_rollback_no_partial_write', False, 'fixture missing')

    check('admin_notice_drop_ok',
          _ok_true(call(a, 'POST', url_a('notice/drop'), {'id': n1}, token=owner))
          and ('%s N1v2' % marker) not in user_notice_titles(user_token))
    check('admin_notice_drop_unknown_400',
          call(a, 'POST', url_a('notice/drop'), {'id': 20_000_000}, token=owner)[0] == 400)
    check('admin_notice_drop_foreign_400',
          foreign_id is not None
          and call(a, 'POST', url_a('notice/drop'), {'id': foreign_id}, token=owner)[0] == 400)
    check('admin_notice_update_foreign_400',
          foreign_id is not None
          and call(a, 'POST', url_a('notice/update'),
                   {'id': foreign_id, 'title': 'x', 'content': 'y'}, token=owner)[0] == 400)

    # --- knowledge: raw body for admin, processed/substituted for the user ---------------
    cat_vis = '%s-visible' % marker
    cat_hidden = '%s-hidden' % marker
    check('admin_knowledge_create_ok',
          _ok_true(call(a, 'POST', url_a('knowledge/save'),
                        {'language': 'en', 'category': cat_vis, 'title': '%s K1' % marker,
                         'body': 'RAW ' + SITE_NAME_TOKEN + ' ' + raw_secret, 'show': '1'},
                        token=owner)))
    check('admin_knowledge_create_hidden_ok',
          _ok_true(call(a, 'POST', url_a('knowledge/save'),
                        {'language': 'en', 'category': cat_hidden, 'title': '%s KH' % marker,
                         'body': 'hidden ' + raw_secret, 'show': '0'}, token=owner)))

    kalist = _data(call(a, 'GET', url_a('knowledge/fetch'), token=owner)[1]) or []
    k1 = next((item.get('id') for item in kalist if item.get('title') == '%s K1' % marker), None)
    kh = next((item.get('id') for item in kalist if item.get('title') == '%s KH' % marker), None)
    detail = _data(call(a, 'GET', url_a('knowledge/fetch?id=%s' % k1), token=owner)[1]) or {}
    check('admin_knowledge_raw_body_kept',
          SITE_NAME_TOKEN in str(detail.get('body', '')) and raw_secret in str(detail.get('body', '')))

    ucats_before = _data(call(a, 'GET', '/api/v1/user/knowledge/getCategory?language=en',
                              token=user_token)[1]) or []
    user_titles = user_knowledge_titles('en')
    check('admin_knowledge_hidden_not_visible_to_user',
          k1 is not None and ('%s K1' % marker) in user_titles
          and ('%s KH' % marker) not in user_titles and cat_hidden not in ucats_before,
          (user_titles, ucats_before))

    user_body = None
    grouped = _data(call(a, 'GET', '/api/v1/user/knowledge/fetch?language=en', token=user_token)[1])
    if isinstance(grouped, dict):
        for items in grouped.values():
            if isinstance(items, list):
                for item in items:
                    if isinstance(item, dict) and item.get('title') == '%s K1' % marker:
                        user_body = str(item.get('body', ''))
    check('admin_knowledge_user_body_substituted',
          user_body is not None and SITE_NAME_TOKEN not in user_body and raw_secret in user_body)

    acats = _data(call(a, 'GET', url_a('knowledge/getCategory'), token=owner)[1]) or []
    check('admin_knowledge_category_sees_all', cat_vis in acats and cat_hidden in acats, acats)
    check('admin_knowledge_show_toggle_visible',
          _ok_true(call(a, 'POST', url_a('knowledge/show'), {'id': kh}, token=owner))
          and ('%s KH' % marker) in user_knowledge_titles('en'))
    ucats_after = _data(call(a, 'GET', '/api/v1/user/knowledge/getCategory?language=en',
                             token=user_token)[1]) or []
    check('admin_knowledge_user_category_after_toggle',
          cat_vis in ucats_after and cat_hidden in ucats_after, ucats_after)
    check('admin_knowledge_drop_ok',
          _ok_true(call(a, 'POST', url_a('knowledge/drop'), {'id': kh}, token=owner))
          and ('%s KH' % marker) not in user_knowledge_titles('en'))

    k_foreign = None
    try:
        psql(database, "INSERT INTO knowledge_articles(language,category,title,body,show) "
                       "VALUES ('en','%s-b','%s foreign','x',true);" % (marker, marker), tenant_b)
        k_foreign = _scalar(psql(database,
            "SELECT id FROM knowledge_articles WHERE title='%s foreign';" % marker, tenant_b, True))
    except Exception as error:  # noqa: BLE001
        check('admin_foreign_knowledge_fixture_created', False, type(error).__name__)
    if k_foreign:
        check('admin_foreign_knowledge_fixture_created', True)
    check('admin_knowledge_foreign_fetch_400',
          k_foreign is not None
          and call(a, 'GET', url_a('knowledge/fetch?id=%s' % k_foreign), token=owner)[0] == 400)
    check('admin_knowledge_foreign_update_400',
          k_foreign is not None
          and call(a, 'POST', url_a('knowledge/save'),
                   {'id': k_foreign, 'language': 'en', 'category': 'z', 'title': 'z', 'body': 'z'},
                   token=owner)[0] == 400)
    check('admin_knowledge_drop_foreign_400',
          k_foreign is not None
          and call(a, 'POST', url_a('knowledge/drop'), {'id': k_foreign}, token=owner)[0] == 400)

    # --- tickets: user save -> admin reply -> wait-flag hand-off -> admin close -----------
    try:
        psql(database, "INSERT INTO tenant_settings(key,value) "
                       "VALUES ('site.ticket_must_wait_reply','\"1\"'::jsonb) "
                       "ON CONFLICT (tenant_id,key) DO UPDATE SET value=excluded.value, "
                       "revision=tenant_settings.revision+1, updated_at=now();", DEFAULT_TENANT)
        wait_flag_ok = True
    except Exception:  # noqa: BLE001
        wait_flag_ok = False
    check('admin_wait_flag_set', wait_flag_ok)

    check('admin_ticket_user_save_ok',
          _ok_true(call(a, 'POST', '/api/v1/user/ticket/save',
                        {'subject': '%s T1' % marker, 'level': '0', 'message': 'init'},
                        token=user_token)))
    utickets = _data(call(a, 'GET', '/api/v1/user/ticket/fetch', token=user_token)[1]) or []
    ticket_id = next((row.get('id') for row in utickets
                      if row.get('subject') == '%s T1' % marker), None)
    check('admin_ticket_user_saved_visible', ticket_id is not None, utickets)

    check('admin_ticket_wait_flag_blocks_user_reply',
          wait_flag_ok and call(a, 'POST', '/api/v1/user/ticket/reply',
                                {'id': ticket_id, 'message': 'user-early'},
                                token=user_token)[0] == 400)

    alist = call(a, 'GET', url_a('ticket/fetch'), token=tickets)[1]
    alist_data = alist.get('data') if isinstance(alist, dict) else None
    alist_total = alist.get('total') if isinstance(alist, dict) else None
    raw_dump = json.dumps(alist)
    own = next((row for row in (alist_data or []) if row.get('id') == ticket_id), None)
    check('admin_ticket_list_raw_shape',
          isinstance(alist_data, list) and isinstance(alist_total, int) and alist_total >= 1
          and own is not None and (own.get('user') or {}).get('email') == user_email,
          (alist_total, own is not None))
    check('admin_ticket_list_no_secret_fields',
          'password' not in raw_dump.lower() and '"token"' not in raw_dump.lower())

    adetail = _data(call(a, 'GET', url_a('ticket/fetch?id=%s' % ticket_id), token=tickets)[1]) or {}
    first_msg = (adetail.get('messages') or [{}])[0]
    check('admin_ticket_detail_first_is_user',
          adetail.get('id') == ticket_id and first_msg.get('is_from_user') is True
          and first_msg.get('is_from_admin') is False)

    check('admin_ticket_reply_ok',
          _ok_true(call(a, 'POST', url_a('ticket/reply'),
                        {'id': ticket_id, 'message': msg_secret}, token=tickets)))
    user_view = _data(call(a, 'GET', '/api/v1/user/ticket/fetch?id=%s' % ticket_id,
                           token=user_token)[1]) or {}
    umessages = user_view.get('message') or []
    check('admin_ticket_user_sees_admin_reply_not_me',
          len(umessages) >= 2 and umessages[-1].get('is_me') is False)
    check('admin_ticket_wait_flag_allows_user_next',
          wait_flag_ok and call(a, 'POST', '/api/v1/user/ticket/reply',
                                {'id': ticket_id, 'message': 'user-next'}, token=user_token)[0] == 200)

    check('admin_ticket_close_ok',
          _ok_true(call(a, 'POST', url_a('ticket/close'), {'id': ticket_id}, token=tickets)))
    check('admin_ticket_user_reply_after_admin_close_400',
          call(a, 'POST', '/api/v1/user/ticket/reply',
               {'id': ticket_id, 'message': 'too-late'}, token=user_token)[0] == 400)
    check('admin_ticket_reply_after_close_400',
          call(a, 'POST', url_a('ticket/reply'),
               {'id': ticket_id, 'message': 'late'}, token=tickets)[0] == 400)

    check('admin_ticket_cross_tenant_detail_400',
          call(b, 'GET', url_b('ticket/fetch?id=%s' % ticket_id), token=b_owner_token)[0] == 400)
    b_list = call(b, 'GET', url_b('ticket/fetch'), token=b_owner_token)[1]
    b_data = b_list.get('data') if isinstance(b_list, dict) else []
    check('admin_ticket_cross_tenant_list_isolated',
          all(row.get('id') != ticket_id for row in (b_data or [])))

    # --- admin reply / close race on one open ticket -------------------------------------
    race_email, race_token, _race_status = register('race')
    call(a, 'POST', '/api/v1/user/ticket/save',
         {'subject': '%s RACE' % marker, 'level': '0', 'message': 'race-init'}, token=race_token)
    race_list = _data(call(a, 'GET', '/api/v1/user/ticket/fetch', token=race_token)[1]) or []
    race_id = next((row.get('id') for row in race_list
                    if row.get('subject') == '%s RACE' % marker), None)

    race_results = []
    race_lock = threading.Lock()

    def _admin_call(endpoint, payload):
        response = call(a, 'POST', url_a(endpoint), payload, token=tickets)
        with race_lock:
            race_results.append((endpoint, response[0],
                                 isinstance(response[1], dict) and response[1].get('data') is True))

    threads = [
        threading.Thread(target=_admin_call,
                         args=('ticket/reply', {'id': race_id, 'message': msg_secret})),
        threading.Thread(target=_admin_call, args=('ticket/close', {'id': race_id})),
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    close_ok = [r for r in race_results if r[0] == 'ticket/close' and r[2]]
    reply_ok = [r for r in race_results if r[0] == 'ticket/reply' and r[2]]
    final_status = _scalar(psql(database, "SELECT status FROM tickets WHERE id=%s;" % race_id,
                                DEFAULT_TENANT, True))
    check('admin_ticket_race_close_exactly_once',
          race_id is not None and len(close_ok) == 1, race_results)
    check('admin_ticket_race_reply_at_most_once', len(reply_ok) <= 1, race_results)
    check('admin_ticket_race_status_consistent', final_status == '1', final_status)

    # --- audit trail: real rows, no content/token leakage ---------------------------------
    # Content actions are authored by the owner admin; ticket reply/close are authored by the
    # tickets.manage admin (xboard_admin_ticket.rs binds actor_admin_id=admin_id), so the two
    # actor groups are queried separately instead of filtering only on owner_id.
    ticket_actor = admins.get('tickets', {}).get('id')
    ticket_actor = ticket_actor if ticket_actor is not None else -1
    owner_rows = psql(database,
                      "SELECT action, resource_type, COALESCE(resource_id,''), details::text "
                      "FROM audit_events WHERE actor_admin_id = %s ORDER BY id;"
                      % (owner_id if owner_id is not None else -1), DEFAULT_TENANT, True) or []
    ticket_rows = psql(database,
                       "SELECT action, resource_type, COALESCE(resource_id,''), "
                       "actor_admin_id::text, details::text FROM audit_events "
                       "WHERE actor_admin_id = %s AND resource_type = 'ticket' ORDER BY id;"
                       % ticket_actor, DEFAULT_TENANT, True) or []
    owner_actions = {row[0] for row in owner_rows if row}
    ticket_rows = [row for row in ticket_rows if row and len(row) >= 5]
    ticket_actions = {row[0] for row in ticket_rows}
    expected_ids = {str(value) for value in (ticket_id, race_id) if value is not None}
    ids_seen = {row[2] for row in ticket_rows}
    check('admin_audit_rows_present', len(owner_rows) > 0 and len(ticket_rows) > 0,
          (len(owner_rows), len(ticket_rows)))
    check('admin_audit_content_actions', set(NOTICE_ACTIONS + KNOWLEDGE_ACTIONS) <= owner_actions,
          sorted(owner_actions))
    check('admin_audit_ticket_actions', {'ticket.reply', 'ticket.close'} <= ticket_actions,
          sorted(ticket_actions))
    check('admin_audit_ticket_actor_and_resource',
          bool(ticket_rows)
          and all(row[1] == 'ticket' for row in ticket_rows)
          and all(row[0] in ('ticket.reply', 'ticket.close') for row in ticket_rows)
          and all(row[3] == str(ticket_actor) for row in ticket_rows)
          and bool(expected_ids) and ids_seen <= expected_ids
          and (ticket_id is None or str(ticket_id) in ids_seen),
          [row[:4] for row in ticket_rows])
    generated_tokens = [tok for tok in (owner, content, tickets, empty, string_roles) if tok]
    dump = json.dumps(owner_rows) + json.dumps(ticket_rows)
    check('admin_audit_no_content_or_token_leak',
          body_secret not in dump and msg_secret not in dump and raw_secret not in dump
          and 'Bearer' not in dump and all(tok not in dump for tok in generated_tokens))

    # --- role/active mutation takes effect immediately -----------------------------------
    try:
        psql(database, "UPDATE admin_users SET roles='[]'::jsonb WHERE id=%s;" % content_id,
             DEFAULT_TENANT)
        check('admin_role_removed_rejected',
              call(a, 'GET', url_a('notice/fetch'), token=content)[0] == 403)
        psql(database, "UPDATE admin_users SET roles='[\"content.manage\"]'::jsonb, "
                       "is_active=false WHERE id=%s;" % content_id, DEFAULT_TENANT)
        check('admin_inactive_rejected',
              call(a, 'GET', url_a('notice/fetch'), token=content)[0] == 403)
        psql(database, "UPDATE admin_users SET is_active=true WHERE id=%s;" % content_id,
             DEFAULT_TENANT)
        check('admin_reactivated_allowed',
              call(a, 'GET', url_a('notice/fetch'), token=content)[0] == 200)
    except Exception as error:  # noqa: BLE001
        check('admin_role_removed_rejected', False, type(error).__name__)

    # --- legacy /api/v1/admin contract: owner-only, every non-owner exactly 401 -----------
    # The legacy surface authenticates with require_admin / admin_token_id, whose SQL now
    # constrains roles @> '["owner"]'.  A missing, low-role or foreign session must be the
    # legacy 401 (never the XBoard 403); the contract is asserted strictly.
    def lcount(sql):
        return _scalar(psql(database, sql, DEFAULT_TENANT, True))

    legacy_reads = ('/api/v1/admin/users', '/api/v1/admin/plans', '/api/v1/admin/orders',
                    '/api/v1/admin/nodes', '/api/v1/admin/audit', '/api/v1/admin/summary')
    for path in legacy_reads:
        name = path.rsplit('/', 1)[-1]
        check('admin_legacy_read_anonymous_401:%s' % name, call(a, 'GET', path)[0] == 401)
        check('admin_legacy_read_user_token_401:%s' % name,
              call(a, 'GET', path, token=user_token)[0] == 401)
        check('admin_legacy_read_owner_200:%s' % name, call(a, 'GET', path, token=owner)[0] == 200)
        for role_name, token in (('empty', empty), ('content', content), ('tickets', tickets)):
            check('admin_legacy_read_%s_401:%s' % (role_name, name),
                  call(a, 'GET', path, token=token)[0] == 401)
    check('admin_legacy_read_foreign_b_token_401',
          call(a, 'GET', '/api/v1/admin/users', token=b_owner_token)[0] == 401)
    check('admin_legacy_read_foreign_a_token_401',
          call(b, 'GET', '/api/v1/admin/users', token=owner)[0] == 401)

    # Legacy writes: payloads are shaped for the handlers' Json extractors so a non-owner is
    # rejected by require_admin (401) rather than a body-extractor 400 first.
    user_uuid = _scalar(psql(database, "SELECT id FROM users WHERE email_normalized = '%s';"
                             % user_email, DEFAULT_TENANT, True))
    status_target = user_uuid if user_uuid else str(uuid.uuid4())
    plan_slug = 'wpadm-%s' % marker
    node_name = 'wpadm-node-%s' % marker
    trade_no = 'WPADM%s' % marker
    audit_actor = content_id if content_id is not None else -1

    def legacy_snapshot():
        return {
            'plans': lcount("SELECT count(*) FROM plans WHERE slug = '%s';" % plan_slug),
            'nodes': lcount("SELECT count(*) FROM logical_nodes WHERE name = '%s';" % node_name),
            'user_zero': lcount("SELECT count(*) FROM users WHERE id = '%s' AND status = 0;"
                                % status_target),
            'orders': lcount("SELECT count(*) FROM orders WHERE trade_no = '%s';" % trade_no),
            'audit': lcount("SELECT count(*) FROM audit_events WHERE actor_admin_id = %s;"
                            % audit_actor),
        }

    try:
        before = legacy_snapshot()
    except Exception:  # noqa: BLE001 - reported through the change checks below, never fatal
        before = None
    legacy_writes = (
        ('plan_create', '/api/v1/admin/plans',
         {'slug': plan_slug, 'name': 'wpadm plan', 'price_minor': 0, 'interval_days': 30,
          'traffic_limit_bytes': 0, 'speed_limit_bps': 0}),
        ('node_create', '/api/v1/admin/nodes', {'name': node_name, 'node_kind': 'vless'}),
        ('user_status', '/api/v1/admin/users/%s/status' % status_target, {'status': 0}),
        ('order_action', '/api/v1/admin/orders/%s/action' % trade_no, {'action': 'paid'}),
    )
    for name, path, payload in legacy_writes:
        check('admin_legacy_write_%s_401' % name,
              call(a, 'POST', path, payload, token=content)[0] == 401)
    check('admin_legacy_write_cross_tenant_401',
          call(a, 'POST', '/api/v1/admin/orders/%s/action' % trade_no, {'action': 'paid'},
               token=b_owner_token)[0] == 401)
    try:
        after = legacy_snapshot()
    except Exception:  # noqa: BLE001
        after = None
    check('admin_legacy_writes_no_db_change',
          before is not None and before == after, (before, after))
    check('admin_legacy_writes_no_audit_row',
          before is not None and after is not None and after['audit'] == before['audit'],
          (before, after))

    # --- restore the wait flag so later suites are unaffected ----------------------------
    try:
        psql(database, "UPDATE tenant_settings SET value='\"0\"'::jsonb, revision=revision+1, "
                       "updated_at=now() WHERE key='site.ticket_must_wait_reply';", DEFAULT_TENANT)
        restored = True
    except Exception:  # noqa: BLE001
        restored = False
    check('admin_wait_flag_restored', restored)
