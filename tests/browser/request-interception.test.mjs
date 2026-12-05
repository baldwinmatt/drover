import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdtempSync,existsSync,rmSync} from 'node:fs';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
const dir=mkdtempSync(join(tmpdir(),'drover-interception-'));
try {
 const marker=join(dir,'cleaned');
 const result=spawnSync(process.execPath,['--input-type=module','-e',`
  import {EventEmitter} from 'node:events';
  import {writeFileSync} from 'node:fs';
  import assert from 'node:assert/strict';
  import {guardRequest} from ${JSON.stringify(new URL('./request-interception.mjs',import.meta.url).href)};
  const emitter=new EventEmitter(),errors=[];let aborted=false;
  emitter.on('request',guardRequest(errors,async()=>{throw Error('synthetic intercepted assertion');}));
  try {
   emitter.emit('request',{isInterceptResolutionHandled:()=>false,abort:async()=>{aborted=true;}});
   await new Promise(r=>setTimeout(r,20));
   assert.equal(errors.length,1);assert.match(String(errors[0]),/synthetic intercepted assertion/);assert(aborted);
  } finally {writeFileSync(${JSON.stringify(marker)},'cleaned');}
 `],{encoding:'utf8',timeout:5000});
 assert(existsSync(marker),'interception rejection bypassed finally cleanup: '+result.stderr);
 assert.equal(result.status,0,result.stderr);
 console.log('request interception cleanup test passed');
}finally{rmSync(dir,{recursive:true,force:true});}
