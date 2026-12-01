// 从 Pandora 的 clash_meta.go 与 clash_meta_rules_data.go 生成 7Board 的 clash_rules.rs（规则文本逐字照搬）。
import fs from 'node:fs';
const dir = process.argv[2];
const out = process.argv[3];
const src = fs.readFileSync(dir + '/clash_meta.go', 'utf8') + '\n' + fs.readFileSync(dir + '/clash_meta_rules_data.go', 'utf8');
const want = { clashMetaRulesHead: 'RULES_HEAD', clashMetaAIRules: 'RULES_AI', clashMetaStreamRules: 'RULES_STREAM', clashMetaRulesTail: 'RULES_TAIL' };
let rs = '// 本文件由 scripts/admin-skin-sub/gen-rules.mjs 从Pandora内置 Clash Meta 规则生成，勿手改。\n' +
  '// AI 与流媒体两组来源 blackmatrix7/ios_rule_script；其余是Pandora自写的域名后缀与网段。\n\n';
for (const [go, name] of Object.entries(want)) {
  const re = new RegExp('const ' + go + ' = `([^`]*)`');
  const m = src.match(re);
  if (!m) { console.error('missing ' + go); process.exit(1); }
  const body = m[1];
  if (body.includes('"#')) { console.error('raw string clash ' + go); process.exit(1); }
  rs += `pub(super) const ${name}: &str = r#"${body}"#;\n\n`;
  console.log(name, body.split('\n').length, 'lines');
}
fs.writeFileSync(out, rs.trimEnd() + '\n');
