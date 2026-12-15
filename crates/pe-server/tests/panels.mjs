import assert from 'node:assert/strict';
import { openChrome, localPage } from './chrome-support.mjs';

const [base,approve,reject]=process.argv.slice(2);
const browser=await openChrome();
const {page,errors,requests,outside}=await localPage(browser,base);
try {
  const loc=selector=>page.locator(selector);
  const click=selector=>loc(selector).click();
  const textVisible=(selector,text)=>loc(selector).getByText(text,{exact:false}).first().waitFor();
  const operation=async(selector,path)=>{
    const result=page.waitForResponse(r=>new URL(r.url()).pathname.endsWith(path)&&r.request().method()!=='GET');
    await click(selector);
    const response=await result;
    assert.ok(response.ok(),response.status()+' '+path);
    return response.json();
  };
  await page.goto(base,{waitUntil:'domcontentloaded'});
  await click('[data-file="notes.txt"]');
  await click('[data-ver="1"]');
  const restored=await operation('#restoreVersion','/versions/1/restore');
  assert.equal(restored.version,3);
  await loc('[data-ver="3"].is-active').waitFor();
  await textVisible('#dPreview','第一版会议记录');
  await click('#dClose');

  await click('[data-filter="tasks"]');
  await click('#planCreator summary');
  await loc('#planForm [name="title"]').fill('浏览器计划');
  await loc('#planForm [name="prompt"]').fill('核对会议记录');
  const plan=await operation('#planForm button','/api/plans');
  await textVisible('#taskDialog','尚未运行');
  const prefix='/plans/'+plan.id;
  const paused=await operation('#taskToggle',prefix+'/toggle');assert.equal(paused.enabled,false);
  assert.equal((await operation('#taskToggle',prefix+'/toggle')).enabled,true);
  await operation('#taskRun',prefix+'/run');
  await textVisible('#tRuns','浏览器计划已核对');
  await click('#tClose');
  await click('#notifyBtn');
  const notification=loc('#notifyList [data-notification]').filter({hasText:'浏览器计划'}).first();
  const nid=await notification.getAttribute('data-notification');
  await operation('[data-notification="'+nid+'"]','/notifications/'+nid+'/read');
  await click('#tClose');
  await click('#notifyBtn');
  assert.equal(await loc('[data-notification="'+nid+'"]').evaluate(e=>e.classList.contains('is-unread')),false);
  await click('#notifyBtn');

  for(const [id,decision,expected] of [[approve,'approve','approved'],[reject,'reject','rejected']]){
    const button='button[data-approval-id="'+id+'"][data-approval-action="'+decision+'"]';
    const response=await operation(button,'/approvals/'+id+'/'+decision);
    assert.equal(response.approval.status,expected);
    await textVisible('.approvals-shelf','文件未');
  }

  await click('[data-panel="watch"]');
  const watcher=await operation('#watchAuto','/api/watch');
  const watch='/watch/'+watcher.watch.id;
  assert.equal((await operation('#watchAuto',watch)).watch.enabled,false);
  assert.equal((await operation('#watchAuto',watch)).watch.enabled,true);
  await operation('#watchStatus [data-watch-check]',watch+'/check');
  await textVisible('#watchThread','回款节点');
  await loc('#watchInput').fill('后续该问谁？');
  await operation('#watchSend',watch+'/messages');
  await textVisible('#watchThread','回访经办人');
  await click('#watchStatus [data-watch-logs]');
  await textVisible('#watchLogOverlay','次运行');
  await loc('#watchLogOverlay .wl-empty').waitFor({state:'hidden'});
  assert.match(await loc('#watchLogOverlay').innerText(),/2 次运行/);
  await click('[data-watch-logs-close]');

  await click('[data-panel="files"]');
  await click('[data-filter="trace"]');
  await textVisible('#fileList','研究答复交付');
  assert.doesNotMatch(await loc('#fileList').innerText(), /交付审校/);
  await click('[data-trace-verdict="low"]');
  await loc('#traceNote').fill('请复核账期');
  const j=await operation('[data-trace-submit]','/judge');
  assert.equal(j.pendingJudgment.state,'pending');
  const confirmed=await operation('[data-trace-confirm="adjust"]','/confirm');
  assert.equal(confirmed.judgment.state,'confirmed');
  await textVisible('#thread','人工复核已完成');
  await page.reload({waitUntil:'domcontentloaded'});
  await loc('#notifyBtn').waitFor();
  assert.deepEqual({errors,requests,outside},{errors:[],requests:[],outside:[]});
  console.log('Chrome M5.1: restore, plan create/toggle/run, notification read, approve/reject, watch check/ask/logs, trace judge/confirm: PASS; page errors=0, console errors=0, HTTP >=400=0, external requests=0');
 } catch(error) {
  console.error('面板诊断',JSON.stringify({errors,requests,outside,url:page.url(),screen:(await page.locator('body').innerText()).slice(0,2200)}));
  throw error;
} finally {await browser.close();}
