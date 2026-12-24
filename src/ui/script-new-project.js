// ---- new project wizard --------------------------------------------------------
// Typed values live in `drafts` under np:, so they survive redraws and leaving the page.
const WIZARD_STEPS=['Project','Hosts','Checkouts','Review'];
const freshWizard=()=>({step:0,hosts:new Set(['local']),checks:new Map(),error:'',busy:false});
let wizard=freshWizard();

const hostLabel=id=>id==='local'?'This machine':id;
const wizardHosts=()=>D.hosts.filter(h=>wizard.hosts.has(h.id)).map(h=>h.id);
const wizardPath=host=>valueOf('np:path:'+host).trim();
const wizardDefaultHost=()=>{const host=valueOf('np:default-host');return wizardHosts().includes(host)?host:'';};
const wizardCheckouts=()=>Object.fromEntries(wizardHosts().map(h=>[h,wizardPath(h)]).filter(([,path])=>path));
// A result belongs to the path it was read for; an edited path is unchecked again.
const wizardCheck=host=>{const check=wizard.checks.get(host);return check?.path===wizardPath(host)?check:null;};

function wizardButton(action,label,host='',primary=false,type='button') {
  return `<button class="b${primary?' primary':''}" type="${type}" data-reading-key="np:${esc(action+host)}" data-wizard="${esc(action)}"${host?` data-host="${esc(host)}"`:''}${wizard.busy?' disabled':''}>${esc(label)}</button>`;
}
function wizardPathStatus(host) {
  const check=wizardCheck(host);
  if(!check) return '';
  if(check.state==='found') return `<p class="muted" data-path-status="${esc(host)}">Folder found.</p>`;
  if(check.state==='unchecked') return `<p class="perr" data-path-status="${esc(host)}">Could not check this path: ${esc(check.message)}</p>`;
  return `<div data-path-status="${esc(host)}"><p class="perr">No folder at this path on ${esc(hostLabel(host))}.</p><div class="actions">${wizardButton('create','Create folder',host)}${wizardButton('create-git','Create folder and git init',host)}</div></div>`;
}
function wizardStep() {
  if(wizard.step===0) return `${field('np:name','Friendly name')}${field('np:slug','Slug (optional, derived from the name)')}<label>Initial priority<select data-key="np:priority" data-default="next" aria-label="Initial priority">${PRIORITIES.map(p=>`<option value="${p}">${p}</option>`).join('')}</select></label>`;
  if(wizard.step===1) return `<fieldset><legend>Hosts this project runs on</legend>${D.hosts.map(h=>`<label><input type="checkbox" data-reading-key="np:host:${esc(h.id)}" data-wizard-host="${esc(h.id)}"${wizard.hosts.has(h.id)?' checked':''}> ${esc(hostLabel(h.id))}</label>`).join('')}</fieldset><label>Default host<select data-key="np:default-host" data-default="" aria-label="Default host"><option value="">No project default</option>${wizardHosts().map(h=>`<option value="${esc(h)}">${esc(hostLabel(h))}</option>`).join('')}</select></label><p class="muted">Add or edit hosts in ${lnk('settings:hub','Settings')}.</p>`;
  if(wizard.step===2) return wizardHosts().length
    ? wizardHosts().map(h=>field('np:path:'+h,'Checkout on '+hostLabel(h))+wizardPathStatus(h)).join('')+'<p class="muted">Use absolute paths. A project runs on the hosts it has a checkout on.</p>'
    : '<p>No host is selected, so there is no checkout to set.</p>';
  const checkouts=Object.entries(wizardCheckouts());
  return `<dl data-wizard-review><dt>Name</dt><dd>${esc(valueOf('np:name').trim())}</dd><dt>Slug</dt><dd>${esc(valueOf('np:slug').trim()||'Derived from the name')}</dd><dt>Priority</dt><dd>${esc(valueOf('np:priority','next'))}</dd><dt>Default host</dt><dd>${esc(wizardDefaultHost()?hostLabel(wizardDefaultHost()):'No project default')}</dd><dt>Checkouts</dt><dd>${checkouts.length?checkouts.map(([h,path])=>`${esc(hostLabel(h))}: <span class="mono">${esc(path)}</span>${wizardCheck(h)?.state==='found'?'':' (folder not confirmed)'}`).join('<br>'):'None'}</dd></dl>`;
}
function newProjectPanel() {
  const unconfirmed=wizard.step===2&&wizardHosts().some(h=>['missing','unchecked'].includes(wizardCheck(h)?.state));
  const next=wizard.step===3?'Create project':wizard.step===2?'Check paths and continue':'Continue';
  return `<h2>New project</h2><p class="muted">Step ${wizard.step+1} of ${WIZARD_STEPS.length}: ${WIZARD_STEPS[wizard.step]}</p><form class="card" data-new-project novalidate>${wizardStep()}${wizard.error?`<p class="perr" role="alert">${esc(wizard.error)}</p>`:''}<div class="actions">${wizardButton('next',next,'',true,'submit')}${unconfirmed?wizardButton('skip','Continue without creating'):''}${wizard.step?wizardButton('back','Back'):''}${wizardButton('cancel','Cancel')}</div></form>`;
}
function openWizard() { go('new-project:'); document.querySelector('[data-new-project] input')?.focus(); }
function closeWizard(next) {
  wizard=freshWizard();
  for(const key of Object.keys(drafts)) if(key.startsWith('np:')) delete drafts[key];
  go(next);
}
function wizardGoTo(step) {
  wizard.step=step;wizard.error='';render();
  document.querySelector('[data-new-project] input:not([type="checkbox"]), [data-new-project] select')?.focus();
}
function wizardNameError() {
  const name=valueOf('np:name').trim(),slug=valueOf('np:slug').trim();
  if(!name) return 'Give the project a friendly name.';
  if(slug&&!/^(?=.{1,40}$)[a-z0-9]+(-[a-z0-9]+)*$/.test(slug)) return 'A slug is up to 40 lowercase letters, digits and single hyphens.';
  if(slug&&D.projects.some(p=>p.slug===slug)) return `The slug ${slug} is already used by another project.`;
  return '';
}
// Locks the form around `work`; false if the wizard was closed meanwhile.
async function whileWizardBusy(work) {
  const current=wizard;
  current.busy=true;current.error='';render();
  await work(current);
  current.busy=false;
  return current===wizard;
}
async function checkWizardPath(host) {
  const path=wizardPath(host);
  try {
    const {exists}=await api('/hosts/'+encodeURIComponent(host)+'/directory?path='+encodeURIComponent(path));
    wizard.checks.set(host,{path,state:exists?'found':'missing'});
  } catch(error) {wizard.checks.set(host,{path,state:'unchecked',message:error.message});}
}
async function checkWizardPaths() {
  const empty=wizardHosts().find(host=>!wizardPath(host));
  if(empty) {wizard.error=`Give a checkout path for ${hostLabel(empty)}, or go back and untick it.`;return render();}
  const entries=Object.entries(wizardCheckouts());
  const relative=entries.find(([,path])=>!path.startsWith('/'));
  if(relative) {wizard.error=`Use an absolute path for ${hostLabel(relative[0])}.`;return render();}
  if(!await whileWizardBusy(()=>Promise.all(entries.map(([host])=>checkWizardPath(host))))) return;
  if(entries.every(([host])=>wizardCheck(host)?.state==='found')) wizardGoTo(3);
  else render();
}
async function createWizardFolder(host,gitInit) {
  const path=wizardPath(host);
  if(wizard.busy||!wizardCheck(host)) return;
  await whileWizardBusy(async current=>{
    await act(()=>post('/hosts/'+encodeURIComponent(host)+'/directory',{path,git_init:gitInit}),'Folder setup failed','np-create:'+host);
    // Read it back whatever happened: the folder can exist after a failed git init or a lost reply.
    if(current===wizard) await checkWizardPath(host);
  });
  render();
}
async function createWizardProject() {
  let project,created;
  const open=await whileWizardBusy(async()=>{
    created=await act(async()=>{project=(await post('/projects',{name:valueOf('np:name').trim(),slug:valueOf('np:slug').trim()||null,priority:valueOf('np:priority','next'),default_host:wizardDefaultHost()||null,checkouts:wizardCheckouts()})).project;},'Create refused','np-project');
  });
  if(!created||!open) return render();
  // Stay where the owner went if they left the wizard while it was saving.
  closeWizard(sel==='new-project:'?'proj:'+project.id:sel);
}
function wizardNext() {
  if(wizard.busy) return;
  if(wizard.step===0) {const error=wizardNameError();if(error) {wizard.error=error;return render();}return wizardGoTo(1);}
  if(wizard.step===1) return wizardGoTo(2);
  if(wizard.step===2) return checkWizardPaths();
  return createWizardProject();
}
function wizardAction(button) {
  const action=button.dataset.wizard,host=button.dataset.host;
  if(action==='back') return wizardGoTo(wizard.step-1);
  if(action==='skip') return wizardGoTo(3);
  if(action==='cancel') return closeWizard('');
  return createWizardFolder(host,action==='create-git');
}
function toggleWizardHost(box) {
  if(box.checked) wizard.hosts.add(box.dataset.wizardHost);else wizard.hosts.delete(box.dataset.wizardHost);
  render();
}
