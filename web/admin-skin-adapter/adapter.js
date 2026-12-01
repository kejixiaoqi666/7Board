/* Isolated admin preview bridge; load before the unmodified skin entry module.
 * Login, me, this preview's admin prefix and three Iconify hosts are adapted.
 * Other requests retain native semantics, except recognizable preview markers may not go out.
 * Chromium's cancellable Navigation API is required; acceptance must verify it.
 */
(() => {
  "use strict";

  const adminPath = window.settings?.secure_path;
  if (typeof adminPath !== "string" || !/^[A-Za-z0-9_-]+$/.test(adminPath)) return;
  const previewPath = `/${adminPath}/skin-preview/`;
  if (location.pathname !== previewPath || window.settings?.base_url !== "") return;

  const nativeFetch = window.fetch.bind(window);
  const NativeXHR = window.XMLHttpRequest;
  const origin = location.origin;
  const adminPrefix = `/api/v2/${adminPath}/`;
  const storageKey = "XBOARD_ACCESS_TOKEN";
  const marker = "admin-skin-preview-memory-only"; // Not a credential.
  let session = null;
  let epoch = 0;
  let loggingIn = false;
  let markerValue = null;
  let removal = null;
  let navigationReady = Boolean(window.navigation?.addEventListener &&
    window.navigation?.currentEntry && typeof window.NavigateEvent === "function");

  function message(text) {
    const show = () => {
      let node = document.getElementById("admin-skin-adapter-message");
      if (!node) {
        node = document.createElement("p");
        node.id = "admin-skin-adapter-message";
        node.setAttribute("role", "alert");
        document.body.prepend(node);
      }
      node.textContent = text;
    };
    if (document.body) show();
    else document.addEventListener("DOMContentLoaded", show, { once: true });
  }

  function signIn() {
    // Never consume an upstream redirect parameter or leave this preview.
    if (location.pathname === previewPath && location.hash !== "#/sign-in") {
      location.replace(`${previewPath}#/sign-in`);
    }
  }

  if (navigationReady) {
    window.navigation.addEventListener("navigate", event => {
      const url = new URL(event.destination.url);
      if (url.origin !== origin || url.pathname !== `/${adminPath}` || url.search) return;
      const fragment = url.hash.slice(1);
      const split = fragment.indexOf("?");
      if ((split < 0 ? fragment : fragment.slice(0, split)) !== "/sign-in") return;
      if (split >= 0) {
        const params = new URLSearchParams(fragment.slice(split + 1));
        if ([...params.keys()].some(key => key !== "redirect") ||
            params.getAll("redirect").length !== 1 || params.get("redirect") !== previewPath) return;
      }
      // Wl removes storage then navigates synchronously. Explicit ns logout only
      // removes storage and changes the preview hash via React Router.
      if (removal) removal.authenticationFailure = true;
      if (!event.cancelable) {
        navigationReady = false;
        discard();
        message("无法安全取消原皮登录导航；此浏览器不兼容，管理登录已禁用。");
        return;
      }
      event.preventDefault();
      queueMicrotask(signIn);
    });
  } else {
    message("管理预览要求支持可取消 Navigation API 的 Chromium；当前浏览器不能开始登录。");
  }

  function discard(expected) {
    if (expected && session !== expected) return;
    session = null;
    markerValue = null;
    epoch += 1;
  }

  async function revoke(old) {
    if (!old) return true;
    try {
      const response = await nativeFetch(`${origin}/api/v1/admin/logout`, {
        method: "POST", headers: { Authorization: `Bearer ${old.token}` },
        credentials: "omit", redirect: "error", cache: "no-store", mode: "same-origin",
        referrerPolicy: "no-referrer", keepalive: true,
      });
      return response.ok || response.status === 401;
    } catch { return false; }
  }

  function logout() {
    // Capture exactly the removed session. Never revoke a later login.
    const pending = { session, epoch, authenticationFailure: false };
    removal = pending;
    markerValue = null;
    queueMicrotask(() => {
      if (removal === pending) removal = null;
      if (pending.epoch !== epoch || session !== pending.session) return;
      discard();
      if (!pending.authenticationFailure) {
        void revoke(pending.session).then(ok => {
          if (!ok) message("已退出本预览，但服务端撤销未确认；本地退出不等于服务端撤销成功。");
        });
      }
      signIn();
    });
  }

  // Page-private view, not physical persistence. Never read or overwrite the
  // shared user's XBOARD_ACCESS_TOKEN, even when enumerating keys or clearing.
  try {
    const backing = window.localStorage;
    const prototype = Storage.prototype;
    const get = prototype.getItem;
    const set = prototype.setItem;
    const remove = prototype.removeItem;
    const key = prototype.key;
    const length = Object.getOwnPropertyDescriptor(prototype, "length").get;
    const visibleKeys = () => {
      const keys = [];
      for (let i = 0; i < length.call(backing); i += 1) {
        const name = key.call(backing, i);
        if (name !== storageKey) keys.push(name);
      }
      if (markerValue !== null) keys.push(storageKey);
      return keys;
    };
    const view = Object.create(null);
    Object.defineProperties(view, {
      getItem: { value: name => String(name) === storageKey ? markerValue : get.call(backing, String(name)) },
      setItem: { value: (name, value) => {
        if (String(name) !== storageKey) return set.call(backing, String(name), String(value));
        if (session) markerValue = JSON.stringify({ value: marker, time: Date.now(), expire: null });
      } },
      removeItem: { value: name => {
        if (String(name) !== storageKey) return remove.call(backing, String(name));
        logout();
      } },
      clear: { value: logout },
      key: { value: index => visibleKeys()[Number(index) >>> 0] ?? null },
      length: { get: () => visibleKeys().length },
    });
    Object.defineProperty(window, "localStorage", { configurable: true, get: () => view });
  } catch {
    navigationReady = false;
    message("无法隔离管理预览存储；为保护公共用户会话，登录已禁用。");
  }
  // Refresh never restores a session, even if the shared origin has a user token.
  signIn();
  window.addEventListener("pageshow", event => {
    if (event.persisted) { discard(); signIn(); }
  });

  function classify(url, method) {
    if (url.origin !== origin || url.username || url.password || url.hash || url.pathname.includes("%")) return null;
    if (url.pathname === "/api/v2/passport/auth/login" && method === "POST") return "login";
    if (url.pathname === "/api/v2/user/info" && method === "GET") return "me";
    if (url.pathname.startsWith(adminPrefix)) return "admin";
    return null;
  }

  // Host classification is deliberately independent of request validity: malformed
  // requests to these providers must fail locally, never fall through to native IO.
  const iconHosts = new Set(["api.iconify.design", "api.simplesvg.com", "api.unisvg.com"]);
  const iconURL = `${origin}${previewPath}icons.json`;
  const iconPrefixes = new Set(["ion", "ph", "tabler"]);
  const iconName = /^[a-z0-9]+(?:-[a-z0-9]+)*(?![\s\S])/;
  let iconData;

  function isIconHost(url) { return iconHosts.has(url.hostname); }

  function loadIcons() {
    // Cache the promise, including failure, across fetch/XHR and all providers.
    // Never derive this URL/options from a caller, the document base or a redirect.
    return iconData ??= Promise.resolve().then(() => nativeFetch(iconURL, {
      method: "GET", credentials: "omit", redirect: "error", mode: "same-origin",
      referrerPolicy: "no-referrer",
    })).then(response => response.ok ? response.json() : null).catch(() => null);
  }

  async function iconResponse(url, method) {
    if (url.href.length > 8192 || method !== "GET" || url.protocol !== "https:" ||
        url.port || url.username || url.password || url.hash) {
      return failure(400, "无效的本地图标请求");
    }
    const path = /^\/([a-z0-9-]{1,32})\.json(?![\s\S])/.exec(url.pathname);
    const params = url.searchParams;
    if (!path || !iconName.test(path[1]) || params.getAll("icons").length !== 1 ||
        [...params.keys()].some(key => key !== "icons")) return failure(400, "无效的本地图标请求");
    const names = params.get("icons").split(",");
    if (!names.length || names.length > 256 || names.some(name =>
      name.length > 64 || !iconName.test(name))) return failure(400, "无效的本地图标名称");
    const prefix = path[1];
    const data = iconPrefixes.has(prefix) ? await loadIcons() : null;
    const collection = data && Object.hasOwn(data, prefix) ? data[prefix] : null;
    const valid = collection?.prefix === prefix &&
      Number.isFinite(collection.width) && collection.width > 0 && collection.width <= 4096 &&
      Number.isFinite(collection.height) && collection.height > 0 && collection.height <= 4096 &&
      collection.icons && typeof collection.icons === "object" && !Array.isArray(collection.icons);
    const icons = Object.create(null);
    const notFound = [];
    for (const name of new Set(names)) {
      const icon = valid && Object.hasOwn(collection.icons, name) ? collection.icons[name] : null;
      if (typeof icon?.body === "string" && icon.body.length <= 65536) icons[name] = { ...icon };
      else notFound.push(name);
    }
    return result(200, { prefix, ...(valid ? { width: collection.width, height: collection.height } : {}),
      icons, not_found: notFound });
  }

  async function iconRequest(url, method, signal) {
    // A caller abort affects only its response, not the shared resource read or
    // another consumer. Icon failures never enter execute()/discard() auth logic.
    if (signal?.aborted) throw new DOMException("Request aborted", "AbortError");
    let abort;
    const canceled = new Promise((resolve, reject) => {
      abort = () => reject(new DOMException("Request aborted", "AbortError"));
      signal?.addEventListener("abort", abort, { once: true });
    });
    try { return await Promise.race([iconResponse(url, method), canceled]); }
    finally { signal?.removeEventListener("abort", abort); }
  }

  function hasMarker(url, headers, body) {
    if (String(url).includes(marker) || [...new Headers(headers).values()].some(value => value.includes(marker))) return true;
    if (typeof body === "string" || body instanceof URLSearchParams) return String(body).includes(marker);
    if (body instanceof FormData) return [...body].some(([key, value]) => key.includes(marker) ||
      (typeof value === "string" && value.includes(marker)));
    return false;
  }

  function result(status, body, originalStatus) {
    const headers = { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" };
    if (originalStatus) headers["X-Admin-Skin-Original-Status"] = String(originalStatus);
    return new Response(JSON.stringify(body), { status, headers });
  }

  function failure(status, text, originalStatus) {
    return result(status, { code: originalStatus || status, status: originalStatus || status,
      message: text, data: null, response: { data: { message: text } } }, originalStatus);
  }

  async function safeError(response, fallback) {
    // Sanitize login/me errors rather than exposing an arbitrary credential echo.
    try {
      const body = await response.json();
      const known = {
        invalid_credentials: "邮箱或密码错误", admin_session_invalid: "管理员会话已失效",
        admin_auth_required: "请先登录管理预览", database_unavailable: "服务暂不可用",
        too_many_attempts: "尝试次数过多，请稍后再试",
      };
      return failure(response.status, known[body?.error] || known[body?.message] || fallback);
    } catch { return failure(response.status, fallback); }
  }

  function headersFor(source, current) {
    const clean = source == null ? new Headers() : new Headers(source);
    clean.delete("Authorization");
    if (current) clean.set("Authorization", `Bearer ${current.token}`);
    return clean;
  }

  function transport(path, method, headers, body, signal) {
    return nativeFetch(`${origin}${path}`, {
      method, headers, body: method === "GET" || method === "HEAD" ? undefined : body,
      signal, credentials: "omit", redirect: "error", cache: "no-store",
      mode: "same-origin", referrerPolicy: "no-referrer", duplex: "half",
    });
  }

  // Original-skin response projections only. Never inspect mutation bodies, add
  // transport options, or route other business responses through a JSON reader.
  const skinPeriods = new Set(["monthly", "quarterly", "half_yearly", "yearly",
    "two_yearly", "three_yearly", "onetime", "reset_traffic"]);
  const paymentFields = {
    Manual: { currency: "string", instructions: "text" },
    EPay: { url: "string", pid: "string", secret_ref: "password", type: "string", currency: "string" },
    Stripe: { checkout_url: "string", secret_ref: "password", api_secret_ref: "password",
      payment_link_id: "string", tolerance_secs: "number", currency: "string" },
  };
  const record = value => value !== null && typeof value === "object" && !Array.isArray(value);
  const uint = value => Number.isSafeInteger(value) && value >= 0;
  const positiveID = value => {
    const number = typeof value === "string" && /^[1-9][0-9]*$/.test(value) ? Number(value) : value;
    return Number.isSafeInteger(number) && number > 0 ? number : null;
  };
  const secretField = key => key === "secret_ref" || key === "api_secret_ref";
  const skinConfigValue = (key, value) => typeof value === "string" &&
    (!secretField(key) || value === "") && (key !== "tolerance_secs" || value === "" ||
      (/^[0-9]+$/.test(value) && Number(value) >= 30 && Number(value) <= 3600));
  const exactKeys = (value, fields) => record(value) && Object.keys(value).length === Object.keys(fields).length &&
    Object.keys(fields).every(key => Object.hasOwn(value, key));

  function projectCoupon(row) {
    // Zod's nullable/default arrays alone would accept dropped restrictions.
    // Only the server can certify that native plan restrictions are representable.
    if (!record(row) || row.skin_editable !== true || row.skin_edit_block_reason !== null ||
        !positiveID(row.id) || typeof row.name !== "string" || !row.name.length ||
        !(row.code === null || typeof row.code === "string") || ![1, 2].includes(row.type) ||
        !uint(row.value) || (row.type === 2 && row.value > 100) ||
        !uint(row.started_at) || !uint(row.ended_at) || row.ended_at <= row.started_at ||
        row.ended_at > 8640000000000 || row.ended_at * 1000 <= Date.now() ||
        !(row.limit_use === null || uint(row.limit_use)) ||
        !(row.limit_use_with_user === null || (uint(row.limit_use_with_user) && row.limit_use_with_user > 0)) ||
        !Object.hasOwn(row, "limit_plan_ids") ||
        !(row.limit_plan_ids === null || Array.isArray(row.limit_plan_ids)) ||
        !Array.isArray(row.skin_limit_period) || row.skin_limit_period.some(period => !skinPeriods.has(period))) return null;
    const plans = row.limit_plan_ids === null ? null : row.limit_plan_ids.map(positiveID);
    if (plans?.some(id => id === null)) return null;
    return { ...row, limit_period: [...row.skin_limit_period], limit_plan_ids: plans };
    // value remains minor currency units (type 1) / percent (type 2). The skin's
    // coupon input, not this bridge, divides/multiplies type-1 values by 100.
    // limit_use is remaining uses, including 0; never substitute the maximum.
  }

  function projectPayment(row) {
    if (!record(row) || !Number.isSafeInteger(row.id) || row.id <= 0 ||
        typeof row.name !== "string" || row.name.length < 2 || row.name.length > 30 ||
        typeof row.enable !== "boolean" || !(row.icon === null || typeof row.icon === "string") ||
        !(row.notify_domain === null || row.notify_domain === "") || !uint(row.handling_fee_fixed) || row.handling_fee_fixed > 1000000000000 ||
        typeof row.skin_handling_fee_percent !== "string" ||
        !/^(?:0|[1-9][0-9]*)(?:\.[0-9]{1,3})?$/.test(row.skin_handling_fee_percent) ||
        Number(row.skin_handling_fee_percent) > 100 ||
        !Object.hasOwn(paymentFields, row.payment)) return null;
    const fields = paymentFields[row.payment];
    if (!exactKeys(row.skin_config, fields) || Object.entries(row.skin_config).some(([key, value]) =>
      !skinConfigValue(key, value))) return null;
    return { ...row, config: { ...row.skin_config }, handling_fee_percent: row.skin_handling_fee_percent };
    // Bu coerces the decimal percent string to a number on submission; no float
    // conversion is needed here. gi has no major/minor conversion for fixed fees.
    // enable is a real boolean for the list switch; Bu does not submit enable.
  }

  function projectPaymentForm(form) {
    if (!record(form)) return null;
    const fields = Object.values(paymentFields).find(candidate => exactKeys(form, candidate));
    if (!fields) return null;
    const projected = {};
    for (const [key, type] of Object.entries(fields)) {
      const field = form[key];
      if (!record(field) || field.type !== type || !skinConfigValue(key, field.skin_value) ||
          (secretField(key) && (field.skin_value !== "" || field.value !== "")) ||
          !["label", "placeholder", "description"].every(name => typeof field[name] === "string") ||
          !Array.isArray(field.options) || field.options.length || typeof field.configured !== "boolean") return null;
      // xi's number handler sends Number(value), incompatible with Bu's
      // record<string,string>. Only this known public integer field is remapped.
      // xi has no password renderer: retain password, NEVER reveal as plain text.
      projected[key] = { ...field, value: field.skin_value,
        type: key === "tolerance_secs" ? "string" : type };
    }
    return projected;
  }

  function skinProjection(url, method) {
    if (method === "POST" && url.pathname === `${adminPrefix}coupon/fetch`) return "coupon";
    if (method === "GET" && url.pathname === `${adminPrefix}payment/fetch`) return "payment";
    if (method === "POST" && url.pathname === `${adminPrefix}payment/getPaymentForm`) return "paymentForm";
    return null;
  }

  async function projectSkinResponse(response, projection) {
    const incompatible = () => failure(502, "管理预览数据投影不完整或不兼容；已拒绝编辑，请使用原生管理页");
    if (!/^application\/json(?:\s*;|$)/i.test(response.headers.get("Content-Type") || "")) return incompatible();
    let body;
    try { body = await response.json(); }
    catch (error) {
      // Bad JSON is a projection failure, not an authentication/network failure.
      // Actual stream reads and abort errors retain C1's execute() semantics.
      if (error instanceof SyntaxError) return incompatible();
      throw error;
    }
    if (!record(body)) return incompatible();
    if (projection === "payment" && Array.isArray(body.data) && body.data.some(row =>
      record(row) && typeof row.notify_domain === "string" && row.notify_domain !== "")) {
      return failure(502, "原皮不支持自定义通知域名；存量域名不会影响真实 checkout，请使用原生管理页");
    }
    let data;
    if (projection === "paymentForm") data = projectPaymentForm(body.data);
    else {
      if (!Array.isArray(body.data) || (projection === "coupon" &&
          (!uint(body.total) || body.total < body.data.length))) return incompatible();
      data = body.data.map(projection === "coupon" ? projectCoupon : projectPayment);
      if (data.some(row => row === null)) return incompatible();
    }
    if (data === null) return incompatible();
    return result(response.status, { ...body, data });
  }

  async function bridge(url, method, headers, body, signal, xhr) {
    const kind = classify(url, method);
    if (!kind) return failure(400, "请求不属于管理预览适配作用域");
    // Authorization from the skin is replaced, not forwarded. Any marker in a
    // different field is rejected rather than escaped or forwarded as data.
    const incoming = new Headers(headers);
    incoming.delete("Authorization");
    if (hasMarker(url.href, incoming, body)) return failure(400, "禁止发送预览占位值");
    if (!navigationReady) return failure(503, "当前浏览器无法安全处理登录导航，管理登录已禁用");

    if (kind === "login") {
      if (loggingIn || session) return failure(409, "请先退出当前管理预览会话");
      let input;
      try { input = JSON.parse(body); } catch { return failure(400, "登录请求格式错误"); }
      if (typeof input?.email !== "string" || typeof input?.password !== "string") return failure(400, "请输入邮箱和密码");
      loggingIn = true;
      const version = epoch;
      try {
        const response = await transport("/api/v1/admin/login", "POST",
          new Headers({ "Content-Type": "application/json" }),
          JSON.stringify({ email: input.email, password: input.password }), signal);
        if (!response.ok) {
          const error = await safeError(response, response.status === 401 ? "邮箱或密码错误" : "管理员登录失败");
          return version === epoch ? error : failure(409, "此登录请求已取消");
        }
        const data = await response.json();
        if (data?.token_type !== "Bearer" || typeof data?.token !== "string" ||
            !/^[A-Za-z0-9._~-]+$/.test(data.token) || !Number.isFinite(data.expires_in) || data.expires_in <= 0) {
          if (typeof data?.token === "string" && /^[A-Za-z0-9._~-]+$/.test(data.token)) await revoke({ token: data.token });
          return failure(502, "管理员登录响应格式不兼容");
        }
        const next = { token: data.token, expires: Date.now() + data.expires_in * 1000 };
        if (version !== epoch || signal?.aborted) {
          await revoke(next);
          return failure(409, "登录请求已取消，请重新登录");
        }
        session = next;
        epoch += 1;
        return result(response.status, { data: { auth_data: marker } });
      } finally { loggingIn = false; }
    }

    const current = session;
    if (!current || current.expires <= Date.now()) {
      discard(current);
      queueMicrotask(signIn);
      return failure(401, "管理员会话已失效，请重新登录");
    }
    const version = epoch;
    // Opt in ONLY this preview's exact payment-save method/path. No body read,
    // no caller query overwrite, no header changes and no public checkout change.
    let adminTarget = url.pathname + url.search;
    if (kind === "admin" && method === "POST" && url.pathname === `${adminPrefix}payment/save`) {
      const values = url.searchParams.getAll("admin_skin_contract");
      if (values.length > 1 || (values.length === 1 && values[0] !== "3")) {
        return failure(400, "管理预览支付契约标志冲突或重复");
      }
      if (!values.length) adminTarget += `${url.search ? "&" : "?"}admin_skin_contract=3`;
    }
    const response = await transport(kind === "me" ? "/api/v1/admin/me" : adminTarget,
      method, headersFor(headers, current), body, signal);
    if (session !== current || version !== epoch) return failure(409, "此请求所属会话已结束");
    if (response.status === 401) {
      const error = await safeError(response, "管理员会话已失效，请重新登录");
      if (session !== current || version !== epoch) return failure(409, "此请求所属会话已结束");
      discard(current);
      queueMicrotask(signIn);
      return error;
    }
    if (response.status === 403 && kind === "admin") {
      // Only the server's own session check distinguishes expiry from permission.
      const check = await transport("/api/v1/admin/me", "GET", headersFor(null, current), null, signal);
      if (session !== current || version !== epoch) return failure(409, "此请求所属会话已结束");
      if (check.status === 401) {
        discard(current);
        queueMicrotask(signIn);
        return failure(401, "管理员会话已失效，请重新登录");
      }
      if (!check.ok) {
        discard(current);
        queueMicrotask(signIn);
        return failure(503, "无法确认管理会话，请重新登录");
      }
      // Original axios clears everything on 403. Wire status remains 403; only
      // its XHR facade becomes 409. No role/permission decision is made here.
      return failure(xhr ? 409 : 403, "没有此操作的管理权限（原始 HTTP 403），当前会话仍有效", 403);
    }
    if (kind === "me") {
      if (!response.ok) {
        const error = await safeError(response, "无法取得管理员资料，请重新登录");
        if (session !== current || version !== epoch) return failure(409, "此请求所属会话已结束");
        discard(current);
        queueMicrotask(signIn);
        return error;
      }
      const data = await response.json();
      if (session !== current || version !== epoch) return failure(409, "此请求所属会话已结束");
      if (!Number.isSafeInteger(data?.id) || typeof data?.email !== "string" ||
          typeof data?.display_name !== "string" || !Array.isArray(data?.roles)) {
        discard(current);
        queueMicrotask(signIn);
        return failure(502, "管理员资料格式不兼容，请重新登录");
      }
      return result(response.status, { data: {
        id: data.id, email: data.email, display_name: data.display_name, roles: data.roles,
        // avatar_url does not exist in admin/me: use the original skin's fallback.
      } });
    }
    const projection = response.ok && skinProjection(url, method);
    if (projection) {
      const projected = await projectSkinResponse(response, projection);
      if (signal?.aborted) throw new DOMException("Request aborted", "AbortError");
      if (session !== current || version !== epoch) return failure(409, "此请求所属会话已结束");
      return projected;
    }
    return response; // Non-target bodies, errors, streams and binary downloads stay untouched.
  }

  async function execute(url, method, headers, body, signal, xhr) {
    const started = epoch;
    try { return await bridge(url, method, headers, body, signal, xhr); }
    catch {
      if (signal?.aborted) throw new DOMException("Request aborted", "AbortError");
      if (epoch === started) { discard(); queueMicrotask(signIn); }
      return failure(503, "管理预览请求失败（网络错误或重定向已拒绝），请重新登录");
    }
  }

  window.fetch = function (input, init) {
    // Inspect metadata without consuming or rewriting an unrelated Request.
    let url, method, headers;
    try {
      url = new URL(input instanceof Request ? input.url : String(input), location.href);
      method = String(init?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase();
      headers = init?.headers ?? (input instanceof Request ? input.headers : undefined);
    } catch { return nativeFetch(input, init); }
    if (isIconHost(url)) {
      return iconRequest(url, method, init?.signal ?? (input instanceof Request ? input.signal : undefined));
    }
    const kind = classify(url, method);
    if (!kind) {
      if (hasMarker(url.href, headers, init?.body)) return Promise.resolve(failure(400, "禁止发送预览占位值"));
      return nativeFetch(input, init);
    }
    return (async () => {
      const request = new Request(input, init);
      const inspectHeaders = new Headers(request.headers);
      inspectHeaders.delete("Authorization");
      if (hasMarker(url.href, inspectHeaders, init?.body)) return failure(400, "禁止发送预览占位值");
      const body = kind === "login" ? await request.text() : request.body;
      return execute(url, request.method, request.headers, body, request.signal, false);
    })();
  };

  // Unrelated requests use real native XHR from open through send and getters.
  // Adapted XHR uses private fetch because native XHR cannot refuse redirects.
  const states = new WeakMap();
  const adapted = xhr => Boolean(states.get(xhr)?.adapted);
  class PreviewXHR extends NativeXHR {
    open(method, address, async = true, username, password) {
      const prior = states.get(this);
      if (prior?.sent && !prior.finished) this.abort();
      const config = { type: this.responseType, timeout: this.timeout, credentials: this.withCredentials };
      const url = new URL(String(address), location.href);
      const upper = String(method).toUpperCase();
      const icon = isIconHost(url);
      const state = { url, method: upper, headers: new Headers(), icon, adapted: icon || Boolean(classify(url, upper)),
        ready: 1, status: 0, text: "", bytes: new ArrayBuffer(0), responseHeaders: new Headers(), sent: false,
        controller: null, timer: null, finished: false, async: async !== false, config,
        invalid: username != null || password != null, rawMethod: method, rawAddress: address };
      states.set(this, state);
      if (!state.adapted) return super.open(...arguments);
      if (!state.async) throw new DOMException("Synchronous adapted XHR is unsupported", "NotSupportedError");
      this.dispatchEvent(new Event("readystatechange"));
    }
    setRequestHeader(name, value) {
      const state = states.get(this);
      if (!state) return super.setRequestHeader(name, value);
      if (state.sent) throw new DOMException("Invalid state", "InvalidStateError");
      state.headers.append(name, value);
      if (!state.adapted) return super.setRequestHeader(name, value);
    }
    send(body = null) {
      const state = states.get(this);
      if (!state) return super.send(body);
      if (state.sent) throw new DOMException("Invalid state", "InvalidStateError");
      if (!state.adapted) {
        if (!hasMarker(state.url.href, state.headers, body)) return super.send(body);
        state.config = { type: super.responseType, timeout: super.timeout, credentials: super.withCredentials };
        state.adapted = true;
        state.blocked = true;
      }
      if (!state.async) throw new DOMException("Synchronous adapted XHR is unsupported", "NotSupportedError");
      state.sent = true;
      state.controller = new AbortController();
      const finish = (event, response, bytes) => {
        if (state.finished || states.get(this) !== state) return;
        state.finished = true;
        clearTimeout(state.timer);
        state.status = response?.status || 0;
        state.responseHeaders = response?.headers || new Headers();
        state.bytes = bytes || new ArrayBuffer(0);
        if (!state.config.type || state.config.type === "text" || state.config.type === "json") {
          state.text = new TextDecoder().decode(state.bytes);
        }
        state.ready = 4;
        this.dispatchEvent(new Event("readystatechange"));
        this.dispatchEvent(new ProgressEvent(event));
        this.dispatchEvent(new ProgressEvent("loadend"));
      };
      state.finish = finish;
      this.dispatchEvent(new ProgressEvent("loadstart"));
      if (state.config.timeout > 0) state.timer = setTimeout(() => {
        state.controller.abort(); finish("timeout");
      }, state.config.timeout);
      const pending = state.blocked ? Promise.resolve(failure(400, "禁止发送预览占位值")) :
        state.invalid ? Promise.resolve(failure(400, "禁止 URL 中的认证信息")) :
          state.icon ? iconRequest(state.url, state.method, state.controller.signal) :
          execute(state.url, state.method, state.headers, body, state.controller.signal, true);
      void pending.then(async response => {
        const responseEpoch = epoch;
        let bytes = await response.arrayBuffer();
        if ((response.status === 401 || response.status === 403) && session && responseEpoch !== epoch) {
          response = failure(409, "此请求所属会话已结束");
          bytes = await response.arrayBuffer();
        }
        finish("load", response, bytes);
      }).catch(() => finish(state.controller.signal.aborted ? "abort" : "error"));
    }
    abort() {
      const state = states.get(this);
      if (!state?.adapted) return super.abort();
      state.controller?.abort();
      if (!state.finished && state.sent) state.finish("abort");
      state.ready = 0;
    }
    get timeout() { return adapted(this) ? states.get(this).config.timeout : super.timeout; }
    set timeout(value) {
      if (!adapted(this)) { super.timeout = value; return; }
      const number = Number(value);
      if (!Number.isFinite(number) || number < 0 || number > 4294967295) throw new TypeError("Invalid timeout");
      states.get(this).config.timeout = Math.trunc(number);
    }
    get responseType() { return adapted(this) ? states.get(this).config.type : super.responseType; }
    set responseType(value) {
      if (!adapted(this)) { super.responseType = value; return; }
      const state = states.get(this);
      if (state.sent) throw new DOMException("Invalid state", "InvalidStateError");
      if (!["", "text", "json", "arraybuffer", "blob"].includes(String(value))) {
        throw new DOMException("Unsupported adapted response type", "NotSupportedError");
      }
      state.config.type = String(value);
    }
    get withCredentials() { return adapted(this) ? states.get(this).config.credentials : super.withCredentials; }
    set withCredentials(value) {
      if (!adapted(this)) { super.withCredentials = value; return; }
      const state = states.get(this);
      if (state.sent) throw new DOMException("Invalid state", "InvalidStateError");
      state.config.credentials = Boolean(value); // Adapted auth never uses cookies.
    }
    get readyState() { return adapted(this) ? states.get(this).ready : super.readyState; }
    get status() { return adapted(this) ? states.get(this).status : super.status; }
    get statusText() { return adapted(this) ? (this.status >= 200 && this.status < 300 ? "OK" : "") : super.statusText; }
    get responseURL() { return adapted(this) ? states.get(this).url.href : super.responseURL; }
    get responseText() {
      if (!adapted(this)) return super.responseText;
      const state = states.get(this);
      if (state.config.type && state.config.type !== "text") throw new DOMException("Invalid response type", "InvalidStateError");
      return state.text;
    }
    get response() {
      if (!adapted(this)) return super.response;
      const state = states.get(this);
      if (state.config.type === "json") {
        if (state.ready !== 4) return null;
        try { return JSON.parse(state.text); } catch { return null; }
      }
      if (state.config.type === "arraybuffer") return state.ready === 4 ? state.bytes : null;
      if (state.config.type === "blob") {
        if (state.ready !== 4) return null;
        return state.blob ??= new Blob([state.bytes], { type: this.getResponseHeader("Content-Type") || "" });
      }
      return state.text;
    }
    get responseXML() { return adapted(this) ? null : super.responseXML; }
    getResponseHeader(name) { return adapted(this) ? states.get(this).responseHeaders.get(name) : super.getResponseHeader(name); }
    getAllResponseHeaders() {
      if (!adapted(this)) return super.getAllResponseHeaders();
      return [...states.get(this).responseHeaders].map(([name, value]) => `${name}: ${value}\r\n`).join("");
    }
    overrideMimeType(type) {
      if (!adapted(this)) return super.overrideMimeType(type);
      // Auth projections are UTF-8 JSON; business binary bytes remain intact.
    }
  }
  window.XMLHttpRequest = PreviewXHR;
})();
