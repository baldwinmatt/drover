// Where the hub keeps its files under a `--state-dir` override root: config/, state/ and share/ (src/paths.rs).
// The JS counterpart of the tier helpers in tests/e2e/common.rs. Path-only helpers never create directories, so they are safe to poll
// before the hub starts; the *File helpers create the tier directory so a test can seed it directly.
import {mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';
export const tierPath=(root,tier,name)=>join(root,tier,name);
export const tierFile=(root,tier,name)=>{mkdirSync(join(root,tier),{recursive:true});return join(root,tier,name);};
export const authTokenPath=root=>tierPath(root,'state','auth-token');
export const hubSocket=root=>tierPath(root,'state','hub.sock');
export const stateFile=root=>tierFile(root,'state','state.json');
export const ledgerFile=root=>tierFile(root,'share','ledger.jsonl');
export const registryFile=root=>tierFile(root,'config','registry.toml');
export const configFile=root=>tierFile(root,'config','config.toml');
export const settingsFile=root=>tierFile(root,'config','settings.toml');
// TOML for the seed files: strings, numbers, booleans, arrays and inline tables; null and undefined entries are omitted.
const tomlValue=v=>Array.isArray(v)?`[${v.map(tomlValue).join(', ')}]`:v!==null&&typeof v==='object'?`{ ${Object.entries(v).filter(([,x])=>x!=null).map(([k,x])=>`${k} = ${tomlValue(x)}`).join(', ')} }`:JSON.stringify(v);
const tomlLines=entries=>Object.entries(entries).filter(([,x])=>x!=null).map(([k,x])=>`${k} = ${tomlValue(x)}\n`).join('');
// Seed config.toml (how the hub connects: hosts by id, restart settings) and settings.toml (launch defaults).
export const seedConfig=(root,{hosts={},restart,defaults}={})=>{
  const sections=[...(restart?[`[restart]\n${tomlLines(restart)}`]:[]),...Object.entries(hosts).map(([id,host])=>`[[hosts]]\n${tomlLines({id,...host})}`)];
  writeFileSync(configFile(root),sections.join('\n'));
  if(defaults)writeFileSync(settingsFile(root),`[defaults]\n${tomlLines(defaults)}`);
};
// The registry holds projects, workstreams and workflows (owner data); machine state keeps only their live runtime identity.
// A reader for the TOML subset the hub writes there: `[[table]]` arrays of `key = value` with strings, numbers, booleans, arrays and inline tables.
const parseValue=text=>{
  let i=0;const skip=()=>{while(text[i]===' ')i++;};
  const value=()=>{skip();
    if(text[i]==='"'){let j=i+1;while(text[j]!=='"'){if(text[j]==='\\')j++;j++;}const s=JSON.parse(text.slice(i,j+1));i=j+1;return s;}
    if(text[i]==='{'){i++;const o={};skip();while(text[i]!=='}'){const m=/^[A-Za-z0-9_-]+/.exec(text.slice(i));i+=m[0].length;skip();i++;o[m[0]]=value();skip();if(text[i]===',')i++;skip();}i++;return o;}
    if(text[i]==='['){i++;const a=[];skip();while(text[i]!==']'){a.push(value());skip();if(text[i]===',')i++;skip();}i++;return a;}
    const m=/^[^,}\]\s]+/.exec(text.slice(i));i+=m[0].length;return m[0]==='true'?true:m[0]==='false'?false:Number(m[0]);};
  return value();
};
export const readRegistry=root=>{
  const registry={projects:[],workstreams:[],workflows:[]};let current=null;
  for(const raw of readFileSync(join(root,'config','registry.toml'),'utf8').split('\n')){
    const line=raw.trim(),table=/^\[\[(\w+)\]\]$/.exec(line),pair=/^([A-Za-z0-9_-]+)\s*=\s*(.*)$/.exec(line);
    if(table)registry[table[1]].push(current={});else if(pair&&current)current[pair[1]]=parseValue(pair[2]);}
  return registry;
};
// Replace registry.toml with the given projects, workstreams and workflows (the hub reads it at start).
export const writeRegistry=(root,{projects=[],workstreams=[],workflows=[]})=>writeFileSync(registryFile(root),
  Object.entries({projects,workstreams,workflows}).flatMap(([name,rows])=>rows.map(row=>`[[${name}]]\n${tomlLines(row)}`)).join('\n'));
