import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import type { Socket } from 'node:net';
import { AccountApiError, createAccountApi, MAX_RESPONSE_BYTES, normalizeBaseUrl } from '../src/index.ts';

const config = { tos_url: null, is_email_verify: 0, is_invite_force: 0, email_whitelist_suffix: 0,
  is_recaptcha: 0, recaptcha_site_key: null, app_description: 'Xboard', app_url: null, logo: null };
const response = (data: unknown) => new Response(JSON.stringify({ status: 'success', data, error: null }));
const hasCode = (code: string) => (error: unknown) => error instanceof AccountApiError && error.code === code;

test('relative bases cannot normalize into another origin or a network path', () => {
  for (const base of ['/\\outside.example/api', '/\t/outside.example/api', '/\n/outside.example/api',
    '/api/..//outside.example', '/%2e%2e//outside.example', '\u0000/api', '/api\u007f', 'https://x.example\\api']) {
    assert.throws(() => normalizeBaseUrl(base), hasCode('INVALID_BASE_URL'), JSON.stringify(base));
  }
  assert.equal(normalizeBaseUrl('/mount/../api/v1/'), '/api/v1');
  assert.equal(normalizeBaseUrl('https://EXAMPLE.test:443/mount/../api/v1/'), 'https://example.test/api/v1');
  assert.equal(normalizeBaseUrl('/'), '');
});

test('oversized open response cancels once and releases the reader without waiting for cancel', async () => {
  let cancelled = 0;
  const body = new ReadableStream<Uint8Array>({
    start(controller) { controller.enqueue(new Uint8Array(MAX_RESPONSE_BYTES + 1)); },
    cancel() { cancelled++; return new Promise<void>(() => {}); },
  });
  const api = createAccountApi({ fetchImpl: async () => new Response(body) });
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    await Promise.race([
      assert.rejects(api.getGuestConfig(), hasCode('RESPONSE_TOO_LARGE')),
      new Promise((_, reject) => { timer = setTimeout(() => reject(new Error('cancel blocked error delivery')), 1000); }),
    ]);
    assert.equal(cancelled, 1);
    assert.equal(body.locked, false);
  } finally { clearTimeout(timer); }
});

test('normal and errored response readers both release their locks', async () => {
  const good = response(config);
  assert.deepEqual(await createAccountApi({ fetchImpl: async () => good }).getGuestConfig(), config);
  assert.equal(good.body?.locked, false);
  const body = new ReadableStream<Uint8Array>({ start(c) { c.error(new Error('fixture reader error')); } });
  await assert.rejects(createAccountApi({ fetchImpl: async () => new Response(body) }).getGuestConfig(), hasCode('NETWORK_ERROR'));
  assert.equal(body.locked, false);
});

test('timeout covers a real loopback response stalled after headers', { timeout: 3000 }, async () => {
  const sockets = new Set<Socket>();
  let sentHeaders = false;
  const server = createServer((_req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.flushHeaders();
    res.write('{');
    sentHeaders = true;
  });
  server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const address = server.address();
  assert.ok(address && typeof address !== 'string');
  try {
    const api = createAccountApi({ baseUrl: `http://127.0.0.1:${address.port}/api/v1`, timeoutMs: 200 });
    await assert.rejects(api.getGuestConfig(), hasCode('TIMEOUT'));
    assert.equal(sentHeaders, true);
  } finally {
    for (const socket of sockets) socket.destroy();
    await new Promise<void>((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
  }
});

test('short password and code echoes fall back to a generic message', async () => {
  for (const secret of ['x', 'xy', 'xyz']) {
    const api = createAccountApi({ fetchImpl: async () => new Response(JSON.stringify({ status: 'fail', message: `输入 ${secret} 不可用` }), { status: 422 }) });
    await assert.rejects(api.login({ email: 'user@example.test', password: secret }), (error: unknown) => {
      assert.ok(error instanceof AccountApiError);
      assert.equal(error.message, 'Request failed with HTTP 422');
      return true;
    });
    await assert.rejects(api.register({ email: 'user@example.test', password: 'fixture-password', invite_code: secret }), (error: unknown) => {
      assert.ok(error instanceof AccountApiError);
      assert.equal(error.message, 'Request failed with HTTP 422');
      return true;
    });
  }
});

test('overlapping long secrets are redacted longest first', async () => {
  const api = createAccountApi({ fetchImpl: async () => new Response(JSON.stringify({ message: 'abcdXYZ abcd' }), { status: 422 }) });
  await assert.rejects(api.register({ email: 'user@example.test', password: 'abcd', invite_code: 'abcdXYZ' }), (error: unknown) => {
    assert.ok(error instanceof AccountApiError);
    assert.equal(error.message, '[redacted] [redacted]');
    return true;
  });
});

test('guest email suffixes reject non-string or empty elements and accept valid lists', async () => {
  for (const whitelist of [[null], [123], [{}], [''], ['example.test', false]]) {
    await assert.rejects(createAccountApi({ fetchImpl: async () => response({ ...config, email_whitelist_suffix: whitelist }) }).getGuestConfig(), hasCode('INVALID_RESPONSE'));
  }
  for (const whitelist of [0, [], ['example.test']]) {
    const result = await createAccountApi({ fetchImpl: async () => response({ ...config, email_whitelist_suffix: whitelist }) }).getGuestConfig();
    assert.deepEqual(result.email_whitelist_suffix, whitelist);
  }
});
