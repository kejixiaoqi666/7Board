#!/usr/bin/env node
// Step2b: actual compiler differential tests. Never bootstrap an application chunk.
// No host object/function enters a VM; only original compiler permits code generation.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { resolve, dirname } from 'node:path';
import { createHash } from 'node:crypto';
import { inflateRawSync } from 'node:zlib';
import { createContext, Script } from 'node:vm';
import * as builder from './build_csp_ez.mjs';
process.on('uncaughtException',e=>{console.error('STOP '+e.name+': '+String(e.message).slice(0,300));process.exitCode=1});
const ROOT=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const ZIP_PIN='506f2db14cac47544df2560d4f44bc9664d2cd294e26567644d9c089cdf470bb';
const hash=b=>createHash('sha256').update(b).digest('hex');
const argv=process.argv.slice(2);
assert.ok(argv.length===0||(argv.length===2&&argv[0]==='--zip'),'usage: node test_csp_ez.mjs [--zip path]');
const zip=readFileSync(argv[1]||'ez-theme-1.0.0.zip');
assert.equal(hash(zip),ZIP_PIN,'archive_pin');
function once(text,anchor){const at=text.indexOf(anchor);assert.ok(at>=0&&at===text.lastIndexOf(anchor),'unique_anchor:'+anchor.slice(0,70));return at}
function between(text,left,right){const start=once(text,left),end=once(text,right);assert.ok(end>start,'anchor_order');return text.slice(start,end)}
// Independent ZIP directory reader: legal JavaScript only, never config or extraction.
function zipDirectory(bytes){
 let end=-1;for(let i=bytes.length-22;i>=Math.max(0,bytes.length-65557);i--)if(bytes.readUInt32LE(i)===0x06054b50){end=i;break}
 assert.ok(end>=0,'zip_eocd');assert.equal(bytes.readUInt16LE(end+4),0);assert.equal(bytes.readUInt16LE(end+6),0);
 const count=bytes.readUInt16LE(end+10),entries=new Map();assert.equal(count,99,'frozen_archive_entry_count');let p=bytes.readUInt32LE(end+16);
 for(let i=0;i<count;i++){
  assert.equal(bytes.readUInt32LE(p),0x02014b50);const ns=bytes.readUInt16LE(p+28),ex=bytes.readUInt16LE(p+30),cs=bytes.readUInt16LE(p+32);
  const name=bytes.subarray(p+46,p+46+ns).toString('utf8');assert.ok(!entries.has(name),'duplicate_zip_entry');
  entries.set(name,{flags:bytes.readUInt16LE(p+8),method:bytes.readUInt16LE(p+10),size:bytes.readUInt32LE(p+24),compressed:bytes.readUInt32LE(p+20),local:bytes.readUInt32LE(p+42)});p+=46+ns+ex+cs;
 }
 return name=>{
  assert.match(name,/^static\/js\/\d+\.db485585\.js$/,'legal_js_only');const e=entries.get(name);assert.ok(e,'missing_entry:'+name);assert.equal(e.flags&1,0);
  const off=e.local;assert.equal(bytes.readUInt32LE(off),0x04034b50);const start=off+30+bytes.readUInt16LE(off+26)+bytes.readUInt16LE(off+28),data=bytes.subarray(start,start+e.compressed);
  assert.ok(e.method===0||e.method===8);const out=e.method===8?inflateRawSync(data):Buffer.from(data);assert.equal(out.length,e.size);return out;
 };
}
const readEntry=zipDirectory(zip),entryName=id=>`static/js/${id}.db485585.js`,js=id=>readEntry(entryName(id)).toString('utf8');
const locales=['zh-CN','vi-VN','en-US','zh-TW','ja-JP','ko-KR','ru-RU','fa-IR'];
const ids=[8488,7300,5442,3744,7018,1900,7121,6015],moduleIds=[98488,67300,35442,53744,77018,61900,67121,6015];
const evidence={archive:ZIP_PIN,dictionaries:[],build:[],coverage:{realMessages:0,realExecutions:0,fixtures:0,fixtureExecutions:0,realNamed:0,realList:0,realPlural:0,realLinked:0},isolation:{}};
function run(ctx,source,filename='ez-isolated-test'){return new Script(source,{filename}).runInContext(ctx,{timeout:20000})}
function realm(dynamic){
 const ctx=createContext(Object.create(null),{codeGeneration:{strings:dynamic,wasm:false}});
 assert.equal(run(ctx,`typeof process+','+typeof require+','+typeof fetch+','+typeof Buffer+','+typeof window+','+typeof document`),'undefined,undefined,undefined,undefined,undefined,undefined');
 if(dynamic)assert.equal(run(ctx,`Function('return 7')()`),7,'original_dynamic_positive_control');
 if(!dynamic){for(const code of [`Function('return 1')()`,`eval('1')`,`(()=>{}).constructor('return 1')()`])assert.throws(()=>run(ctx,code),/Code generation from strings disallowed/)}
 assert.throws(()=>run(ctx,`new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0]))`),/Wasm code generation disallowed/);return ctx;
}
const dictRealm=realm(false),original=js(6432);
// Actual Babel defineProperty helper; omit unrelated core-js imports/installations.
const helper=between(original,'function s(e){var t=function(e,t){if("object"!=','},4764(e,t,n)');
run(dictRealm,`const i={A:e=>typeof e};${helper};const defineProperty=a;`);
run(dictRealm,`
const syntheticSite={SITE_CONFIG:{siteName:'EZ_TEST_SITE',landingText:{}}};
function req(id){if(id===80394)return syntheticSite;if(id===34002)return {A:defineProperty};throw Error('unapproved_dictionary_dependency:'+id)}
req.r=()=>{};req.d=(out,defs)=>{if(Array.isArray(defs)){if(defs.length!==3||defs[0]!=='default'||defs[1]!==0)throw Error('export_shape');out.default=defs[2]}else for(const key of Object.keys(defs))Object.defineProperty(out,key,{get:defs[key],enumerable:true})};
`);
function factoryBody(text,id){
 const at=once(text,`${id}(`);assert.equal(text.slice(-4),'}]);');let end=text.length-4;
 if(id===33800)end=once(text,'},53744(e,o,r)')+1;
 const fragment=text.slice(at+String(id).length,end);assert.match(fragment,/^\([^)]*\)\{/);assert.ok(fragment.endsWith('}'),'factory_end');return 'function'+fragment;
}
function dictionary(text,id){return JSON.parse(run(dictRealm,`JSON.stringify((()=>{const out={};(${factoryBody(text,id)})({},out,req);return out.default})())`))}
function flatten(obj,path='',result=Object.create(null)){
 assert.ok(obj&&typeof obj==='object'&&!Array.isArray(obj),'dictionary_object:'+path);
 for(const key of Object.keys(obj)){assert.ok(!['__proto__','constructor','prototype'].includes(key),'unsafe_dictionary_key');const p=path?path+'.'+key:key;if(typeof obj[key]==='string'){assert.ok(!(p in result),'duplicate_key');result[p]=obj[key]}else flatten(obj[key],p,result)}return result;
}
const dictionaries=[];
function addDictionary(family,locale,data,source){const flat=flatten(data),size=Object.keys(flat).length;const expected=family==='fallback'?161:family==='registry-duplicate'?742:[749,738,748,742,742,742,742,742][locales.indexOf(locale)];assert.equal(size,expected,'frozen_dictionary_key_count:'+family+'/'+locale);dictionaries.push({family,locale,data,flat});evidence.dictionaries.push({family,locale,source,keys:size,contentSha256:hash(JSON.stringify(flat))})}
for(let i=0;i<ids.length;i++)addDictionary('full',locales[i],dictionary(js(ids[i]),moduleIds[i]),entryName(ids[i]));
const fallback=dictionary(js(8153),88153);assert.deepEqual(Object.keys(fallback).sort(),[...locales].sort(),'fallback_locale_completeness');
for(const locale of locales)addDictionary('fallback',locale,fallback[locale],entryName(8153));
const duplicateTw=dictionary(js(3800),53744);assert.deepEqual(duplicateTw,dictionaries.find(d=>d.family==='full'&&d.locale==='zh-TW').data,'duplicate_tw_dictionary');
addDictionary('registry-duplicate','zh-TW',duplicateTw,entryName(3800));
const registry=factoryBody(js(3800),33800),registryPairs=[...registry.matchAll(/"([a-z]{2}-[A-Z]{2})":([a-z]).default/g)];
assert.equal(registryPairs.length,7);assert.deepEqual(registryPairs.map(m=>m[1]).sort(),locales.filter(l=>l!=='vi-VN').sort());
const registryDependencies=Object.fromEntries(dictionaries.filter(d=>d.family==='full'&&d.locale!=='vi-VN').map(d=>[moduleIds[locales.indexOf(d.locale)],{default:d.data}]));
const registryActual=JSON.parse(run(dictRealm,`JSON.stringify((()=>{const modules=${JSON.stringify(registryDependencies)},out={};const load=id=>{if(!Object.hasOwn(modules,id))throw Error('registry_dependency');return modules[id]};load.r=req.r;load.d=req.d;(${registry})({},out,load);return out.default})())`));
assert.deepEqual(registryActual,Object.fromEntries(dictionaries.filter(d=>d.family==='full'&&d.locale!=='vi-VN').map(d=>[d.locale,d.data])),'actual_registry_resolution');
const loader=js(6882);assert.ok(loader.includes('l='+JSON.stringify(locales)),'actual_loader_locale_list');
for(let i=0;i<ids.length;i++)assert.ok(loader.includes(`n.e(${ids[i]}).then(()=>n(${moduleIds[i]}))`),'actual_loader_module:'+locales[i]);
assert.ok(loader.includes('n.e(8153).then(()=>n(88153))')&&loader.includes('n(33800)'),'both_dictionary_paths');
console.log('PASS dictionary discovery: full=8 fallback=8 duplicate=1 registry=7; no real config loaded');
const sources=builder.readZip(zip),built1=builder.buildFromZip(zip),built2=builder.buildFromZip(zip);
assert.deepEqual(built1.manifest,built2.manifest,'manifest_determinism');assert.equal(builder.ASSETS.length,3,'asset_count');
for(const asset of builder.ASSETS){
 assert.ok(['static/js/5678.db485585.js','static/js/6432.db485585.js','static/js/index.db485585.js'].includes(asset.entry),'registered_entry');const src=sources[asset.entry],actual=readFileSync(resolve(ROOT,asset.output));assert.equal(hash(src),asset.inputSha256);assert.equal(src.length,asset.inputSize);builder.assertSource(asset.entry,src);
 const mutated=Buffer.from(src);mutated[0]^=1;assert.throws(()=>builder.assertSource(asset.entry,mutated));assert.throws(()=>builder.buildAsset(asset.entry,mutated));
 const sourceText=src.toString('latin1');
 const expectedIds={
  'static/js/5678.db485585.js':['register_map_json_only'],
  'static/js/6432.db485585.js':['i18n_jt_to_existing_ast_interpreter','remove_node_dynamic_require_fallback'],
  'static/js/index.db485585.js':['webpack_explicit_browser_global'],
 };
 assert.deepEqual(asset.patches.map(p=>p.id),expectedIds[asset.entry],'four_authorized_patch_ids');
 let expected='',cursor=0;
 for(const patch of asset.patches){
  const at=once(sourceText,patch.oldText);assert.equal(at,patch.offset,'fixed_patch_offset');assert.ok(at>=cursor,'nonoverlapping_ordered_patches');
  assert.equal(patch.oldText.length,patch.oldSize);assert.equal(hash(patch.oldText),patch.oldSha256);assert.equal(patch.newText.length,patch.newSize);assert.equal(hash(patch.newText),patch.newSha256);
  assert.throws(()=>builder.transformText(asset.entry,sourceText.replace(patch.oldText,'')));
  assert.throws(()=>builder.transformText(asset.entry,sourceText+patch.oldText));
  expected+=sourceText.slice(cursor,at)+patch.newText;cursor=at+patch.oldText.length;
 }
 expected+=sourceText.slice(cursor);assert.equal(actual.toString('latin1'),expected,'only_four_authorized_regions_changed');
 const first=built1.outputs[asset.entry],second=built2.outputs[asset.entry];assert.ok(Buffer.isBuffer(first)&&Buffer.isBuffer(second),'output_buffer');assert.deepEqual(first,second,'rebuild_repeat');assert.deepEqual(actual,first,'disk_matches_rebuild');
 assert.equal(hash(actual),asset.outputSha256);assert.equal(actual.length,asset.outputSize);assert.equal(builder.sha256(actual),hash(actual),'independent_hash');
 assert.doesNotMatch(actual.toString('utf8'),/\bnew\s+Function\b|\beval\s*\(|\bFunction\s*\(/,'no_dynamic_calls:'+asset.entry);
 evidence.build.push({entry:asset.entry,inputSha256:hash(src),outputSha256:hash(actual),outputSize:actual.length});
}
console.log('PASS three artifact pins, independent hashes, repeat rebuild, disk equality, dynamic-call bans');
const derived=readFileSync(resolve(ROOT,builder.ASSETS.find(a=>a.entry===entryName(6432)).output)).toString('utf8');
function compilerRealm(text,dynamic){
 assert.ok(text.includes('function r(e,t){}n.d(t,{hU:()=>jn,s9:()=>Fn});'),'actual_warn_noop');const ctx=realm(dynamic),pure=between(text.slice(once(text,'34841(e,t,n)')),'const o="undefined"!=typeof window;',';const Ft=');
 const resolver=between(text,'mt=function(e,t){if(!x(e))return null;',',yt=ut,').slice(3);
 run(ctx,`'use strict';const __INTLIFY_PROD_DEVTOOLS__=false;function r(e,t){}${pure};const resolveMessage=${resolver};`);
 assert.equal(run(ctx,'typeof jt+","+typeof Ye+","+typeof resolveMessage'),'function,function,function');assert.equal(/new Function/.test(pure),dynamic,'different_actual_compiler_paths');evidence[dynamic?'originalCompiler':'derivedCompiler']={sha256:hash(pure),bytes:Buffer.byteLength(pure),resolverSha256:hash(resolver)};return ctx;
}
const oldRealm=compilerRealm(original,true),newRealm=compilerRealm(derived,false);
// Count real dynamic compilation, transparently delegating only inside the original VM.
run(oldRealm,`let originalCodegenCalls=0;const NativeFunction=Function;globalThis.Function=new Proxy(NativeFunction,{construct(target,args){originalCodegenCalls++;return Reflect.construct(target,args)},apply(target,self,args){originalCodegenCalls++;return Reflect.apply(target,self,args)}});`);
evidence.isolation={originalStrings:true,derivedStrings:false,dictionaryStrings:false,wasm:false,hostCapabilities:false,appExecuted:false,realConfig:false};
const harness=`
const stats={named:0,list:0,plural:0,linked:0,modifier:0};
function astFeatures(node,found=new Set()){if(!node||typeof node!=='object')return found;if(node.type===4)found.add('named');if(node.type===5)found.add('list');if(node.type===1)found.add('plural');if(node.type===6)found.add('linked');for(const k of Object.keys(node))if(k!=='loc')Array.isArray(node[k])?node[k].forEach(n=>astFeatures(n,found)):astFeatures(node[k],found);return found}
function exercise(payload){
 for(const key of Object.keys(stats))stats[key]=0;
 const dict=payload.data,flat=payload.flat,locale=payload.locale,outputs=[],counts={named:0,list:0,plural:0,linked:0};const cache=Object.create(null),active=new Set();
 function compile(message){if(!Object.hasOwn(cache,message))cache[message]=jt(message,{onError:e=>{throw e}});return cache[message]}
 for(const key of Object.keys(flat)){
  const message=flat[key],ast=ge({location:false}).parse(message),features=astFeatures(ast);for(const f of features)counts[f]++;
  const namedKeys=new Set();function visit(n){if(!n||typeof n!=='object')return;if(n.type===4)namedKeys.add(n.key);for(const k of Object.keys(n))if(k!=='loc')Array.isArray(n[k])?n[k].forEach(visit):visit(n[k])}visit(ast);
  const choices=features.has('plural')?[0,1,2,5,-1]:[2];
  for(const choice of choices)for(const variant of [0,1]){
   const named=Object.create(null);named.name=variant?'named_name_Ω':17;for(const k of namedKeys)named[k]=variant?'named_'+k+'_Ω':17;named.count=choice;named.n=choice;
   const list=Array.from({length:32},(_,i)=>variant?'list_'+i+'_Ω':i+10),modifiers=St({locale,messages:{}}).modifiers;
   for(const k of Object.keys(modifiers)){const fn=modifiers[k];modifiers[k]=(...args)=>{stats.modifier++;return fn(...args)}}
   function lookup(link){stats.linked++;const m=resolveMessage(dict,link);if(typeof m!=='string')throw Error('unresolved_real_link:'+link);if(active.has(link))throw Error('link_cycle:'+link);return ctx=>{active.add(link);try{return compile(m)(ctx)}finally{active.delete(link)}}}
   const ctx=Ye({locale,named,list,pluralIndex:choice,messages:lookup,modifiers}),rawNamed=ctx.named,rawList=ctx.list,rawPlural=ctx.plural;
   ctx.named=k=>{stats.named++;return rawNamed(k)};ctx.list=i=>{stats.list++;return rawList(i)};ctx.plural=cases=>{stats.plural++;return rawPlural(cases)};
   const result=compile(message)(ctx);if(typeof result!=='string')throw Error('non_string_output');outputs.push([key,choice,variant,result]);
  }
 }return {outputs,counts,stats:{...stats}};
}
`;
run(oldRealm,harness);run(newRealm,harness);
function comparePayload(payload,label){
 const script=`JSON.stringify(exercise(${JSON.stringify(payload)}))`;let a,b;
 try{a=run(oldRealm,script,label+'-original');b=run(newRealm,script,label+'-derived')}catch(e){throw Error('compiler_execution:'+label+':'+e.name+':'+e.message)}
 if(a!==b)throw Error('STOP_DIFFERENTIAL_MISMATCH:'+label+':old='+hash(a)+':new='+hash(b));return JSON.parse(a);
}
for(const d of dictionaries){
 const result=comparePayload(d,d.family+'/'+d.locale),c=evidence.coverage;c.realMessages+=Object.keys(d.flat).length;c.realExecutions+=result.outputs.length;c.realNamed+=result.counts.named;c.realList+=result.counts.list;c.realPlural+=result.counts.plural;c.realLinked+=result.counts.linked;
 Object.assign(evidence.dictionaries.find(x=>x.family===d.family&&x.locale===d.locale),{executions:result.outputs.length,shapes:result.counts,contextCalls:result.stats});
 console.log('PASS dictionary '+d.family+'/'+d.locale+' keys='+Object.keys(d.flat).length+' outputs='+result.outputs.length);
}
// Additional fixtures are counted separately, never presented as package messages.
const fixtureData={target:{name:'MiXeD {name}',nested:'@:target.name'},named:'Hello {name}: {count}',list:'{0} / {1}',two:'one {n} | many {n}',three:'zero | one {n} | many {n}',linked:'@:target.name',nested:'@:target.nested',upper:'@.upper:target.name',lower:'@.lower:target.name',capitalize:'@.capitalize:target.name',literal:"literal {'@'} {'{'} {'}'} {'|'}"};
const fixtureFlat=flatten(fixtureData),f=comparePayload({locale:'en-US',data:fixtureData,flat:fixtureFlat},'extra-fixtures');
evidence.coverage.fixtures=Object.keys(fixtureFlat).length;evidence.coverage.fixtureExecutions=f.outputs.length;evidence.fixtureContextCalls=f.stats;evidence.fixtureShapes=f.counts;
assert.ok(f.stats.named>0&&f.stats.list>0&&f.stats.plural>0&&f.stats.linked>0&&f.stats.modifier>0,'fixture_real_context_branches');
const got=(k,n=2,v=1)=>f.outputs.find(x=>x[0]===k&&x[1]===n&&x[2]===v)?.[3];
assert.equal(got('named'),'Hello named_name_Ω: 2');assert.equal(got('list'),'list_0_Ω / list_1_Ω');
assert.equal(got('three',0),'zero');assert.equal(got('three',1),'one 1');assert.equal(got('three',2),'many 2');assert.equal(got('two',1),'one 1');assert.equal(got('two',2),'many 2');
assert.equal(got('linked'),'MiXeD named_name_Ω');assert.equal(got('upper'),'MIXED NAMED_NAME_Ω');assert.equal(got('lower'),'mixed named_name_ω');assert.equal(got('capitalize'),'MiXeD named_name_Ω');assert.equal(got('nested'),'MiXeD named_name_Ω');assert.equal(got('literal'),'literal @ { } |');
assert.equal(evidence.coverage.realMessages,7975,'frozen_all_dictionary_keys');assert.equal(evidence.coverage.realExecutions,15950,'frozen_real_executions');assert.equal(evidence.coverage.realNamed,149);for(const field of ['realList','realPlural','realLinked'])assert.equal(evidence.coverage[field],0,'package_shape_changed:'+field);assert.equal(evidence.coverage.fixtures,12);assert.equal(evidence.coverage.fixtureExecutions,40);
evidence.originalCodegenCalls=run(oldRealm,'originalCodegenCalls');assert.ok(evidence.originalCodegenCalls>1000,'actual_original_codegen_invoked');console.log('PASS extra fixtures with explicit expected named/list/plural/link/modifier outputs');
console.log('EVIDENCE '+JSON.stringify(evidence));console.log('ALL TESTS PASSED');
