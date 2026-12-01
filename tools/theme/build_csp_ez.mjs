#!/usr/bin/env node
// rev3 ez-build: deterministic, local-only modern-browser CSP transform.
// Only three pinned JS entries are decompressed in memory; no bundle execution or config copy.
// Library: readZip(Buffer), buildAsset(entry, Buffer), build({[entry]: Buffer}), buildFromZip(Buffer).
// CLI requires --zip <local path>; --check never writes. latin1 preserves untouched bytes.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { inflateRawSync } from 'node:zlib';
export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
export const MANIFEST_REL = 'tools/contracts/ez_csp_manifest.json';
export const ZIP_SIZE = 2109493;
export const ZIP_SHA256 = '506f2db14cac47544df2560d4f44bc9664d2cd294e26567644d9c089cdf470bb';
export const CONTEXT_WINDOW = 400;
function freeze(value) {
  if (value && typeof value === 'object') {
    for (const v of Object.values(value)) freeze(v);
    Object.freeze(value);
  }
  return value;
}
export const ASSETS = freeze([
  {
    "entry": "static/js/5678.db485585.js",
    "output": "web/ez-theme/static/js/5678.db485585.js",
    "inputSize": 1028151,
    "inputSha256": "e193fab7af838fb127cb26e7c7cd6a5fc2aae9469d1e5a5ba30eedee3e5430ff",
    "outputSize": 1028080,
    "outputSha256": "bce573dd3f140037150cae74eb2eccd13edd5fa92c7a5cb04ba48e1fdfeac82b",
    "oldText": "this._geoJSON=U(i=e)?\"undefined\"!=typeof JSON&&JSON.parse?JSON.parse(i):new Function(\"return (\"+i+\");\")():i",
    "newText": "this._geoJSON=U(i=e)?JSON.parse(i):i",
    "patches": [
      {
        "id": "register_map_json_only",
        "oldText": "this._geoJSON=U(i=e)?\"undefined\"!=typeof JSON&&JSON.parse?JSON.parse(i):new Function(\"return (\"+i+\");\")():i",
        "newText": "this._geoJSON=U(i=e)?JSON.parse(i):i",
        "offset": 532485,
        "oldSize": 107,
        "oldSha256": "26ce8408a4fb29f17b6972281f009d6dddd49f982340f536a3673e43fc4b597a",
        "newSize": 36,
        "newSha256": "ce51e2648e39ad2eca2cdd4b43fb2f802c40f15200ef16ff42bc1b0ba6dd4d27",
        "contextBeforeSha256": "53dd7cae4a583a4fe27b3eb53e794e44c850e9e7e9a7ba1ba1fea37cea97a64f",
        "contextAfterSha256": "0d295d0d6766e5a5c792f4bc31db4bb64517a7c02a76ed39daa242f84e882692"
      }
    ]
  },
  {
    "entry": "static/js/6432.db485585.js",
    "output": "web/ez-theme/static/js/6432.db485585.js",
    "inputSize": 469764,
    "inputSha256": "99612485b817b1c3e8bc85fb5d547123b377b139f68a34fbc55551df110cae52",
    "outputSize": 469704,
    "outputSha256": "f4ec89fb2344ccd8dc21d1e37a4fb0e31c01d1f394fd8a2ae7a6aff8248697c6",
    "oldText": "const{code:o,detectError:i}=Dt(e,t),s=new Function(`return ${o}`)();return i?s:Mt[n]=s",
    "newText": "const{ast:o,detectError:i}=Dt(e,{...t,location:!1,jit:!0}),s=It(o);return i?s:Mt[n]=s",
    "patches": [
      {
        "id": "i18n_jt_to_existing_ast_interpreter",
        "oldText": "const{code:o,detectError:i}=Dt(e,t),s=new Function(`return ${o}`)();return i?s:Mt[n]=s",
        "newText": "const{ast:o,detectError:i}=Dt(e,{...t,location:!1,jit:!0}),s=It(o);return i?s:Mt[n]=s",
        "offset": 222386,
        "oldSize": 86,
        "oldSha256": "9facebe21897f85ba21becfe4bab527ee2958d00a8751ef8a83a33c3cc1a0af9",
        "newSize": 85,
        "newSha256": "8f1f1614b85b81472a059a366a863c7af18a44ef3f68aa856352ffa4446c4b3e",
        "contextBeforeSha256": "061d872d7b0bfc79c251e341cc7e88f1ed8bca7f276df3a9289c2d01ddeba926",
        "contextAfterSha256": "df223474c9894ed801bcf550379ed32b6059bc373f9b56359e470c239ba1416d"
      },
      {
        "id": "remove_node_dynamic_require_fallback",
        "oldText": "try{return Function('return require(\"'+e+'\")')()}catch(e){}",
        "newText": "",
        "offset": 315064,
        "oldSize": 59,
        "oldSha256": "8235f6ecd719892c753b5a28200fa9f82b1419c698953554d559ad91a60ab02e",
        "newSize": 0,
        "newSha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "contextBeforeSha256": "6dde084dc747141ff332dbf79003fc3e56ec9b2049191ac92ebd1c25b0d86b39",
        "contextAfterSha256": "0c7322e9e613b8d322927882b90a2692ecf7b048850f06774ae2aed1d2dcc583"
      }
    ]
  },
  {
    "entry": "static/js/index.db485585.js",
    "output": "web/ez-theme/static/js/index.db485585.js",
    "inputSize": 6194,
    "inputSha256": "53e48ce0a040b4760d2a072671dd8ac09e32536caf3d579deaece9f14bef5c07",
    "outputSize": 6174,
    "outputSha256": "6290efe89e30111816a2213124da4a707ac7e3f136ccb36f63d71f296289349a",
    "oldText": "r.g=function(){if(\"object\"==typeof globalThis)return globalThis;try{return this||new Function(\"return this\")()}catch(e){if(\"object\"==typeof window)return window}}()",
    "newText": "r.g=function(){if(\"object\"==typeof globalThis)return globalThis;if(\"object\"==typeof self)return self;if(\"object\"==typeof window)return window}()",
    "patches": [
      {
        "id": "webpack_explicit_browser_global",
        "oldText": "r.g=function(){if(\"object\"==typeof globalThis)return globalThis;try{return this||new Function(\"return this\")()}catch(e){if(\"object\"==typeof window)return window}}()",
        "newText": "r.g=function(){if(\"object\"==typeof globalThis)return globalThis;if(\"object\"==typeof self)return self;if(\"object\"==typeof window)return window}()",
        "offset": 2813,
        "oldSize": 164,
        "oldSha256": "c5236753d89221229786fcdef9efb5c403d91e92e9a29cbd425ee7cd4fdbe24a",
        "newSize": 144,
        "newSha256": "e901f0ba414252355b9bf05781b9073c045806250459c5f5b5396abf32995d21",
        "contextBeforeSha256": "d235b92f2ef4c262edec658224c3e3cd545130c26bede53793c4708a74f52186",
        "contextAfterSha256": "c846e3187f499b7c88680ba8912239be2e625fd8b960c62b50b1bade57a2b608"
      }
    ]
  }
]);

export function sha256(data) {
  return createHash('sha256').update(typeof data === 'string' ? Buffer.from(data, 'latin1') : data).digest('hex');
}
function assetFor(entry) {
  const a = ASSETS.find(a => a.entry === entry);
  if (!a) throw new Error('unknown_asset');
  return a;
}
function occurrences(text, sub) {
  let count = 0, pos = 0;
  while ((pos = text.indexOf(sub, pos)) !== -1) { count++; pos += sub.length; }
  return count;
}
export function assertSource(entry, bytes) {
  const a = assetFor(entry);
  if (!Buffer.isBuffer(bytes)) throw new Error('source_not_buffer');
  if (bytes.length !== a.inputSize || sha256(bytes) !== a.inputSha256) throw new Error('input_sha256_mismatch:' + entry);
}
function assertNoDynamicCalls(text) {
  if (/\bnew\s+Function\b/.test(text)) throw new Error('output_new_function');
  if (/\bFunction\s*\(/.test(text)) throw new Error('output_function_call');
  if (/\beval\s*\(/.test(text)) throw new Error('output_eval');
}
// Public transform also validates full input; no unchecked mutation interface.
export function transformText(entry, text) {
  if (typeof text !== 'string') throw new Error('source_not_string');
  const a = assetFor(entry);
  assertSource(entry, Buffer.from(text, 'latin1'));
  for (const p of a.patches) {
    if (occurrences(text, p.oldText) !== 1 || text.indexOf(p.oldText) !== p.offset) throw new Error('anchor_count_or_offset:' + p.id);
    if (p.oldText.length !== p.oldSize || sha256(p.oldText) !== p.oldSha256) throw new Error('anchor_hash:' + p.id);
    if (p.newText.length !== p.newSize || sha256(p.newText) !== p.newSha256) throw new Error('replacement_hash:' + p.id);
    const before = text.slice(p.offset - CONTEXT_WINDOW, p.offset);
    const after = text.slice(p.offset + p.oldSize, p.offset + p.oldSize + CONTEXT_WINDOW);
    if (before.length !== CONTEXT_WINDOW || after.length !== CONTEXT_WINDOW || sha256(before) !== p.contextBeforeSha256 || sha256(after) !== p.contextAfterSha256) throw new Error('anchor_context_hash:' + p.id);
  }
  let output = '', cursor = 0;
  const patches = [];
  for (const p of a.patches) {
    if (p.offset < cursor) throw new Error('overlapping_patches');
    output += text.slice(cursor, p.offset);
    const outputOffset = output.length;
    output += p.newText;
    patches.push({ id: p.id, sourceOffset: p.offset, outputOffset, oldSize: p.oldSize, newSize: p.newSize });
    cursor = p.offset + p.oldSize;
  }
  output += text.slice(cursor);
  // Independently compare every unchanged segment and replacement.
  let src = 0, dst = 0;
  for (const p of a.patches) {
    const size = p.offset - src;
    if (output.slice(dst, dst + size) !== text.slice(src, p.offset)) throw new Error('diff_unchanged_range');
    dst += size;
    if (output.slice(dst, dst + p.newSize) !== p.newText) throw new Error('diff_replacement');
    dst += p.newSize;
    src = p.offset + p.oldSize;
  }
  if (output.slice(dst) !== text.slice(src)) throw new Error('diff_suffix');
  assertNoDynamicCalls(output);
  if (entry === 'static/js/6432.db485585.js') {
    const wire = '__INTLIFY_JIT_COMPILATION__?bt(';
    if (occurrences(text, wire) !== 1 || occurrences(output, wire) !== 1 || !output.includes('}):bt(jt),')) throw new Error('intlify_wiring_changed');
  }
  return { output, patches };
}
export function buildAsset(entry, bytes) {
  assertSource(entry, bytes);
  const a = assetFor(entry), result = transformText(entry, bytes.toString('latin1'));
  const outBytes = Buffer.from(result.output, 'latin1');
  if (outBytes.length !== a.outputSize || sha256(outBytes) !== a.outputSha256) throw new Error('output_frozen_mismatch:' + entry);
  return { ...result, outBytes };
}

// Restricted reader for this pinned ZIP, not a general extraction API.
// Hash before parsing; decompress only allowlisted files; never write archive entries.
export function readZip(bytes) {
  if (!Buffer.isBuffer(bytes)) throw new Error('zip_not_buffer');
  if (bytes.length !== ZIP_SIZE || sha256(bytes) !== ZIP_SHA256) throw new Error('zip_sha256_mismatch');
  const eocd = bytes.length - 22;
  if (bytes.readUInt32LE(eocd) !== 0x06054b50 || bytes.readUInt16LE(eocd + 20) !== 0 || bytes.readUInt16LE(eocd + 4) !== 0 || bytes.readUInt16LE(eocd + 6) !== 0) throw new Error('zip_eocd');
  const count = bytes.readUInt16LE(eocd + 10), centralSize = bytes.readUInt32LE(eocd + 12), centralOffset = bytes.readUInt32LE(eocd + 16);
  if (count !== bytes.readUInt16LE(eocd + 8) || centralOffset + centralSize !== eocd) throw new Error('zip_central_bounds');
  let pos = centralOffset;
  const inputs = Object.create(null), seen = new Set();
  for (let i = 0; i < count; i++) {
    if (pos + 46 > eocd || bytes.readUInt32LE(pos) !== 0x02014b50) throw new Error('zip_central_header');
    const flags = bytes.readUInt16LE(pos + 8), method = bytes.readUInt16LE(pos + 10), compressedSize = bytes.readUInt32LE(pos + 20), size = bytes.readUInt32LE(pos + 24);
    const nameSize = bytes.readUInt16LE(pos + 28), extraSize = bytes.readUInt16LE(pos + 30), commentSize = bytes.readUInt16LE(pos + 32), offset = bytes.readUInt32LE(pos + 42);
    const next = pos + 46 + nameSize + extraSize + commentSize;
    if (next > eocd) throw new Error('zip_name_bounds');
    const entry = bytes.subarray(pos + 46, pos + 46 + nameSize).toString('utf8');
    if (seen.has(entry)) throw new Error('zip_duplicate_entry');
    seen.add(entry);
    const a = ASSETS.find(a => a.entry === entry);
    if (a) {
      if (flags !== 0 || method !== 8 || size !== a.inputSize || bytes.readUInt16LE(pos + 34) !== 0) throw new Error('zip_entry_metadata:' + entry);
      if (offset + 30 > centralOffset || bytes.readUInt32LE(offset) !== 0x04034b50) throw new Error('zip_local_header');
      const localNameSize = bytes.readUInt16LE(offset + 26), localExtraSize = bytes.readUInt16LE(offset + 28);
      if (bytes.readUInt16LE(offset + 6) !== flags || bytes.readUInt16LE(offset + 8) !== method || bytes.readUInt32LE(offset + 18) !== compressedSize || bytes.readUInt32LE(offset + 22) !== size || bytes.readUInt32LE(offset + 14) !== bytes.readUInt32LE(pos + 16) || localNameSize !== nameSize) throw new Error('zip_local_metadata');
      const start = offset + 30 + localNameSize + localExtraSize;
      if (start + compressedSize > centralOffset || !bytes.subarray(offset + 30, offset + 30 + localNameSize).equals(bytes.subarray(pos + 46, pos + 46 + nameSize))) throw new Error('zip_local_bounds');
      const data = inflateRawSync(bytes.subarray(start, start + compressedSize), { maxOutputLength: a.inputSize });
      assertSource(entry, data);
      inputs[entry] = data;
    }
    pos = next;
  }
  if (pos !== eocd || Object.keys(inputs).length !== ASSETS.length) throw new Error('zip_missing_entries');
  return inputs;
}

const DESCRIPTIONS = freeze({
  register_map_json_only: 'Modern browser registerMap: JSON.parse strings only; preserve non-string identity and JSON.parse exceptions.',
  i18n_jt_to_existing_ast_interpreter: 'Use existing official JIT AST + It interpreter. Preserve surrounding type guard, warnHtmlMessage, onCacheKey, cache lookup, detectError and successful caching; retain compiler wiring.',
  remove_node_dynamic_require_fallback: 'Modern browsers only: delete the 59-byte Node-guarded dynamic require fallback; retain Node guard and process.getBuiltinModule try/catch. Node compatibility is not required.',
  webpack_explicit_browser_global: 'Discover globalThis, then explicit self/window, without dynamic code or implicit this.',
});
export function buildManifest() {
  const self = readFileSync(fileURLToPath(import.meta.url));
  return {
    contract: 'rev3-ez-build',
    kind: 'ez_modern_browser_csp_transform_manifest',
    archive: { name: 'ez-theme-1.0.0.zip', size: ZIP_SIZE, sha256: ZIP_SHA256 },
    transform_file: { path: 'tools/theme/build_csp_ez.mjs', size: self.length, sha256: sha256(self) },
    source_audit: {
      path: 'tools/theme/step2_csp_ez.audit.log',
      note: 'Prior audit predates modern-browser contract and searched constructor sites only. Full re-audit found bare Function at byte 315075 in module 89429; its 59-byte fallback is a separate patch below.',
      byte_offsets_zero_based: true,
      new_function_offsets: { '5678': [532557], '6432': [222424], index: [2894] },
      bare_function_offsets: { '6432': [315075] },
    },
    scope: { modern_browser_only: true, node_compatibility_required: false, private_configuration_extracted: false, bundle_executed_by_builder: false },
    assets: ASSETS.map(a => ({
      source: { entry: a.entry, size: a.inputSize, sha256: a.inputSha256 },
      output: { path: a.output, size: a.outputSize, sha256: a.outputSha256 },
      patches: a.patches.map(p => ({
        id: p.id, count: 1, source_offset: p.offset,
        anchor_before_size: p.oldSize, anchor_before_sha256: p.oldSha256,
        replacement_size: p.newSize, replacement_sha256: p.newSha256,
        context_window: CONTEXT_WINDOW, context_before_sha256: p.contextBeforeSha256, context_after_sha256: p.contextAfterSha256,
        description: DESCRIPTIONS[p.id],
      })),
    })),
    verification: { differing_regions: 4, output_new_function_count: 0, output_bare_function_call_count: 0, output_eval_count: 0, deterministic: true, intlify_wiring_unchanged: true, browser_acceptance: false },
  };
}

// Missing or surplus inputs fail; no filesystem output from the library APIs.
export function build(inputs) {
  if (!inputs || typeof inputs !== 'object' || Array.isArray(inputs)) throw new Error('inputs_not_record');
  const keys = Object.keys(inputs);
  if (keys.length !== ASSETS.length || keys.some(entry => !ASSETS.some(a => a.entry === entry))) throw new Error('input_entries_mismatch');
  const outputs = Object.create(null), results = Object.create(null);
  for (const a of ASSETS) {
    if (!Object.hasOwn(inputs, a.entry)) throw new Error('input_entries_mismatch');
    const result = buildAsset(a.entry, inputs[a.entry]);
    outputs[a.entry] = result.outBytes;
    results[a.entry] = result;
  }
  return { outputs, results, manifest: buildManifest() };
}
export function buildFromZip(bytes) { return build(readZip(bytes)); }

function main(args) {
  let zipPath, check = false;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--zip' && !zipPath && args[i + 1] && !args[i + 1].startsWith('--')) zipPath = args[++i];
    else if (args[i] === '--check' && !check) check = true;
    else throw new Error('usage: build_csp_ez.mjs --zip <local-zip-path> [--check]');
  }
  if (!zipPath) throw new Error('explicit_zip_path_required');
  const result = buildFromZip(readFileSync(resolve(zipPath)));
  const manifestBytes = Buffer.from(JSON.stringify(result.manifest, null, 2) + '\n');
  if (check) {
    for (const a of ASSETS) {
      if (!readFileSync(resolve(ROOT, a.output)).equals(result.outputs[a.entry])) throw new Error('checked_output_mismatch:' + a.entry);
    }
    if (!readFileSync(resolve(ROOT, MANIFEST_REL)).equals(manifestBytes)) throw new Error('checked_manifest_mismatch');
  } else {
    // Complete all input validation and transforms before the first write.
    for (const a of ASSETS) {
      const path = resolve(ROOT, a.output);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, result.outputs[a.entry]);
    }
    writeFileSync(resolve(ROOT, MANIFEST_REL), manifestBytes);
  }
  console.log(JSON.stringify({ status: check ? 'CHECK_PASS' : 'BUILD_PASS', archiveSha256: ZIP_SHA256, outputs: result.manifest.assets.map(a => a.output), manifest: MANIFEST_REL, manifestSha256: sha256(manifestBytes), transformSha256: result.manifest.transform_file.sha256 }, null, 2));
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { main(process.argv.slice(2)); }
  catch (error) { console.error(error.message); process.exitCode = 1; }
}
