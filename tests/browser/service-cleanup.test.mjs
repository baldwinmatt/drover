// Host-only fixture regression: no browser, Herdr or native manager is invoked.
import assert from 'node:assert/strict';
import {mkdtempSync,writeFileSync,readFileSync,existsSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {uninstallSuccessfulService} from './service-cleanup.mjs';
const dir=mkdtempSync(join(tmpdir(),'dv24-browser-cleanup-host-'));
try {
  const unit=join(dir,'synthetic.plist'),firstFailure=join(dir,'first-failure.json');
  writeFileSync(unit,'owned synthetic definition');
  writeFileSync(firstFailure,'original bounded failure');
  let calls=0;
  const uninstall=()=>{calls++;rmSync(unit);};
  assert.equal(uninstallSuccessfulService(true,true,uninstall),true);
  assert.equal(calls,0,'failed installed native fixture makes no uninstall call');
  assert.equal(readFileSync(unit,'utf8'),'owned synthetic definition');
  assert.equal(readFileSync(firstFailure,'utf8'),'original bounded failure');
  assert.equal(uninstallSuccessfulService(false,true,uninstall),false);
  assert.equal(uninstallSuccessfulService(false,false,uninstall),false);
  assert.equal(calls,0,'uninstalled fixture has no native cleanup');
  assert.equal(uninstallSuccessfulService(true,false,uninstall),false);
  assert.equal(calls,1,'successful installed fixture uninstalls exactly once');
  assert.equal(existsSync(unit),false);
  writeFileSync(unit,'retained after cleanup refusal');
  let installed=true;
  assert.throws(()=>{installed=uninstallSuccessfulService(installed,false,()=>{throw Error('synthetic cleanup refusal');});},/synthetic cleanup refusal/);
  assert.equal(installed,true,'refused cleanup retains installed state');
  assert.equal(readFileSync(unit,'utf8'),'retained after cleanup refusal');
  console.log(JSON.stringify({result:'passed',checks:['failed installation preserved without manager call','first failure retained','already uninstalled no-op','successful uninstall once','refused cleanup preserves state'],nativeCalls:0}));
} finally {rmSync(dir,{recursive:true,force:true});}
