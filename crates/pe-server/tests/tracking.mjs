import assert from 'node:assert/strict';
import {openChrome,localPage} from './chrome-support.mjs';
import {describeModelChanges} from '../../../web/ui/approvals/model-change.js';

function checkSavedMappingLabels() {
  const sheet = "模型 A'组";
  const payload = {
    validation: {engine: 'pe-excel', allBindingsVerified: true},
    actuals: [{sheet, cell: 'C6'}, {sheet, cell: 'D6'}],
    changes: [
      {ref: "'模型 A''组'!C6"},
      {ref: "'模型 A''组'!D6", bindingVerified: false},
      {ref: "'模型 A''组'!E6"},
    ],
  };
  const labels = () => describeModelChanges(payload).map(row => row.location.split(' · ').at(-1));
  assert.deepEqual(labels(), ['映射已验证', '映射未验证', '映射未验证']);
  delete payload.validation.allBindingsVerified;
  assert.deepEqual(labels(), ['映射未验证', '映射未验证', '映射未验证']);
}

const base=process.argv[2];
const browser=await openChrome();
const {page,errors,requests,outside}=await localPage(browser,base);
const loc=s=>page.locator(s);
const click=s=>loc(s).click();
const step=async(selector,endpoint)=>{
  const [r]=await Promise.all([
    page.waitForResponse(r=>new URL(r.url()).pathname.endsWith(endpoint) && r.request().method()==='POST'),
    click(selector),
  ]);
  assert.ok(r.ok(),r.status()+' '+endpoint);
  return r.json();
};
try {
  await page.goto(base,{waitUntil:'domcontentloaded'});
  await click('#fileFilters [data-filter="tracking"]');
  await click('[data-track-new]');
  await loc('#trackSetupDialog').waitFor();
  if (!await loc('#tsTargetSelect').isVisible()) await click('[data-setup-change]');
  await loc('#tsTargetSelect').selectOption('book.xlsx');
  await loc('#tsRunNow').uncheck();
  const tracking=await step('[data-setup-create]','/trackings');
  const id=tracking.id;
  await loc('#trackTitle').waitFor();
  await click('[data-track-dashboard]');
  for(const name of ['valuation-summary','version-change','sensitivity-matrix','falsification-panel']){
    const card=loc('.dash-dialog [data-section="'+name+'"]');
    await card.waitFor();await card.scrollIntoViewIfNeeded();
    const details=card.locator('details:not([open]) > summary');
    if(await details.count())await details.first().click();
  }
  assert.equal(await loc('.dash-dialog .dash-error').count(),0);
  await click('[data-dash-close]');
  const prepared=await step('[data-track-prepare-model]','/model/prepare');
  assert.equal(prepared.material.version,1);
  await click('.model-mapping > summary');
  await click('[data-model-add="input"]');
  const input=loc('[data-model-row="input"]');
  await input.locator('[name="label"]').fill('收入');
  await input.locator('[name="unit"]').fill('万元');await input.locator('[name="period"]').fill('2025');
  await input.locator('[name="sheet"]').fill('经营模型');await input.locator('[name="cell"]').fill('C6');await input.locator('[name="verified"]').check();
  await click('[data-model-add="output"]');
  const output=loc('[data-model-row="output"]');
  await output.locator('[name="label"]').fill('毛利');await output.locator('[name="sheet"]').fill('经营模型');await output.locator('[name="cell"]').fill('C8');
  await loc('[name="writeEnabled"]').check();
  await step('[data-track-model-form] button[type="submit"]','/model/bindings');
  await step('[data-disclosure-preview]','/model/disclosure');
  await loc('[data-disclosure-input="0"]').selectOption({index:1});
  await step('[data-disclosure-confirm]','/model/bindings');
  const run=await step('#trackDialog footer [data-track-run]','/run');
  const mapping = loc('#trackDialog .approval-card .ap-change small').filter({hasText:'（C6）'});
  const location = await mapping.innerText();
  assert.match(location, /映射已验证/);
  assert.doesNotMatch(location, /映射未验证/);
  const accept=await step('#trackDialog [data-approval-action="approve"]','/approve');
  assert.equal(accept.approval.payload.changes[0].bindingVerified, true);
  checkSavedMappingLabels();
  assert.equal(accept.approval.execution.applied,true);
  assert.equal(accept.approval.execution.outputs[0].value,'475');assert.equal(accept.approval.execution.version,2);
  await loc('#trackDialog').getByText('下载工作模型 v2').waitFor();
  await step('[data-track-sync-monitors]','/monitors/activate');
  await step('[data-track-check-monitors]','/monitors/check');
  await loc('#trackDialog .monitor-item').filter({hasText:'已触发'}).first().waitFor();
  const refreshed=await step('[data-track-refresh-events]','/events/refresh');
  assert.ok(refreshed.events.some(e=>e.title==='disclosure.csv'));
  const undone=await step('[data-notify-undo="'+run.runId+'"]','/undo');
  assert.equal(undone.reverted.length,2);
  const material=await page.evaluate(async id=>(await fetch('/api/materials/'+encodeURIComponent(id))).json(),'working:'+id);
  assert.equal(material.version,3);assert.equal(material.versions[0].sha256,prepared.material.versions[0].sha256);
  assert.deepEqual(errors,[]);assert.deepEqual(requests,[]);assert.deepEqual(outside,[]);
  console.log('M5.2 Chrome: Tracking → Dashboard (4) → prepare → bindings → disclosure → run → approve (v2, output=475) → monitors → events → undo (v3, SHA-256=v1). exceptions/consoleErrors=0, HTTP>=400=0, external=0');
} catch(error) {
  console.error('Chrome diagnostics',JSON.stringify({errors,requests,outside,body:(await loc('body').innerText()).slice(-2200)}));throw error;
} finally {await browser.close();}
