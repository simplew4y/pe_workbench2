import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { openChrome, localPage } from './chrome-support.mjs';

const [base, pdf, book] = process.argv.slice(2);
const official='https://www1.hkexnews.hk/listedco/listconews/sehk/2025/0408/2025040800668_c.pdf';
const browser=await openChrome();
try {
  const {page,errors,requests,outside}=await localPage(browser,base);
  // Keep the optional tracking panel pending until the first real click.
  let unlock;
  const pending=new Promise(resolve=>{unlock=resolve;});
  await page.route(url=>url.pathname==='/api/trackings',async route=>{
    await pending;
    await route.fallback();
  },{times:1});
  const ready=page.waitForResponse(r=>new URL(r.url()).pathname==='/api/sessions' && r.request().method()==='POST');
  await page.goto(base,{waitUntil:'domcontentloaded'});await ready;
  await page.locator('#fileInput').setInputFiles([
    {name:'brief.pdf',mimeType:'application/pdf',buffer:readFileSync(pdf)},
    {name:'甲公司经营简表.xlsx',mimeType:'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',buffer:readFileSync(book)},
    {name:'来源.txt',mimeType:'text/plain',buffer:Buffer.from('公告链接 '+official+'\r\n先扣除预付款。\r\n按客户列示 <b>不含税</b>。\r\n审计待办')}
  ]);
  await page.locator('#nextActions [data-next-action]').filter({hasText:'形成投资框架'}).click();
  const prompt = await page.locator('#input').inputValue();
  unlock();
  assert.match(prompt, /请解读估值模型 `甲公司经营简表\.xlsx`/);
  assert.doesNotMatch(prompt, /undefined/);
  await page.locator('#input').fill('请分析应收风险，引用附件物理页。');await page.locator('#sendBtn').click();
  const working=async()=>{
    await page.locator('.msg.user [data-question-file]').first().waitFor();
    assert.equal(await page.locator('.msg.user [data-question-file]').count(),3);
    assert.equal(await page.locator('[data-chip-id]').count(),0);
    await page.locator('#liveStatus').filter({hasText:'正在核对数据与出处'}).waitFor();
    assert.equal(await page.locator('.msg.assistant .msg-body').count(),0);
    assert.doesNotMatch(await page.locator('.msg.assistant').last().textContent(), /客户回款|首稿|审校|存货库龄/);
  };
  await working();
  await page.reload({waitUntil:'domcontentloaded'});
  await working();
  console.log('review hidden');
  // Failed exchange reads are separate from the clickable evidence trail.
  const check=await page.evaluate(async()=>{
    const {messageHTML}=await import('/ui/chat/renderer.js');
    const root=document.createElement('div');
    const lead={kind:'url',issuer:'<img src=x>',year:'2021',url:'https://static.cninfo.com.cn/original.pdf'};
    root.innerHTML=messageHTML({role:'assistant',text:'链接未核实。',turnId:'test',status:'completed',
      unreadFilings:[lead,{...lead,url:'javascript:alert(1)'}]});
    return [root.querySelectorAll('.filing-leads a').length,root.querySelectorAll('.answer-sources a').length,
      root.querySelector('.filing-leads img')===null,root.querySelector('.filing-leads a')?.getAttribute('rel')];
  });
  assert.deepEqual(check,[1,0,true,'noopener noreferrer']);
  // Keep source line breaks when a chat answer is selected for pasting.
  const lines = await page.evaluate(async () => {
    const {messageHTML} = await import('/ui/chat/renderer.js');
    const root = document.body.appendChild(document.createElement('div'));
    root.innerHTML = messageHTML({role:'assistant',turnId:'lines',status:'completed',
      text:'**第一项**\n第二项  \n第三项\n\n补充说明'});
    const body = root.querySelector('.msg-body');
    getSelection().selectAllChildren(body);
    const result = [body.innerText, getSelection().toString()];
    root.remove();
    return result;
  });
  const expected = '第一项\n第二项\n第三项\n\n补充说明';
  assert.deepEqual(lines, [expected, expected]);
  const row=page.locator('.msg.assistant').last();
  await row.locator('.msg-body').filter({hasText:'存货库龄'}).waitFor();
  assert.equal(await page.locator('.msg.assistant').count(),1);
  assert.doesNotMatch(await row.textContent(),/已按核验|首稿|审校|核验与轨迹|应核对客户回款。/);
  assert.equal(await row.locator('.verify-badge,.verification-trace,.audit-changes').count(),0);
  const sources=row.locator('.answer-sources');
  assert.equal(await sources.locator('a').count(),0);
  assert.match(await row.locator('.listed-links').innerText(),/未读取目标网页/);
  const link=row.locator('.listed-links a');assert.equal(await link.getAttribute('href'),official);assert.equal(await link.getAttribute('target'),'_blank');
  await sources.locator('button[data-locator="IS!B2"]').click();
  await page.locator('#dPreview .cited-cell').waitFor();assert.equal(await page.locator('#dPreview .cited-cell').innerText(),'100');
  await page.locator('#dClose').click();
  const lineLink = sources.locator('button[data-locator="L2–3"]');
  await lineLink.click();
  const excerpt = page.locator('#dPreview mark.cited-lines');
  await excerpt.waitFor();
  assert.equal(await excerpt.textContent(),'先扣除预付款。\n按客户列示 <b>不含税</b>。');
  assert.equal(await excerpt.locator('b').count(),0);
  assert.match(await page.locator('#dPreview').innerText(),/第 2–3 行/);
  assert.equal(await page.locator('#restoreVersion').isVisible(), false);
  await page.locator('#dClose').click();
  // A citation to an unavailable version must not silently open today's text.
  await lineLink.evaluate(el => {
    const original = el.dataset.version;
    el.dataset.version = '9999';
    el.click();
    el.dataset.version = original;
  });
  await page.getByText('引用版本不可用，请核对文件版本。', {exact:true}).waitFor();
  assert.equal(await page.locator('#dialog').isVisible(), false);
  await sources.locator('button[data-locator="p.1"]').click();
  await page.waitForSelector('#dPreview iframe[src*="#page=1"]');assert.match(await page.locator('#dPreview').innerText(),/第 1 页/);
  await page.locator('#dClose').click();await page.reload({waitUntil:'domcontentloaded'});await row.locator('.msg-body').filter({hasText:'存货库龄'}).waitFor();
  assert.match(await page.locator('.msg.assistant .msg-body').last().innerText(),/存货库龄/);
  // Only the index of an approved sentence is available after reload.
  await page.locator('[data-panel="research"]').click();
  const journal = page.locator('#researchView');
  await journal.waitFor();
  assert.equal(await journal.locator('.journal-entry').count(), 1);
  assert.equal(await page.locator('[data-trace-verdict]').count(), 0);
  assert.match(await journal.innerText(), /应核对客户回款和存货库龄/);
  assert.doesNotMatch(await journal.innerText(), /捏造结论|关联资料已换版|应核对客户回款。/);
  await journal.locator('button[data-research-turn]').click();
  assert.equal(await row.evaluate(e => document.activeElement === e), true);
  await page.locator('[data-panel="watch"]').click();
  assert.equal(await journal.isVisible(), false);
  assert.equal(await page.locator('#watchView').isVisible(), true);
  await page.locator('[data-panel="files"]').click();
  assert.equal(await page.locator('#filesView').isVisible(), true);
  // An actual local read is visible separately from an answer citation.
  const trail=row.locator('.research-sources');
  await trail.locator('summary').click();
  assert.match(await trail.innerText(),/Revenue 100/);
  assert.equal(await trail.locator('button[data-locator="p.1"]').count(),1);
  await page.locator('#input').fill('已有追问');
  await row.locator('[data-scenario-turn]').click();
  const readyScenario=()=>page.locator('#scenarioInsert:enabled').waitFor();
  await readyScenario();
  assert.equal(await page.locator('[name=discount_pct]').inputValue(),'9');
  assert.equal(await page.locator('.scenario-grid td').count(),25);
  await page.locator('#scenarioPin').click();await readyScenario();
  await page.locator('[data-grid-row="3"][data-grid-column="2"]').click();await readyScenario();
  assert.equal(await page.locator('[name=discount_pct]').inputValue(),'10');
  assert.match(await page.locator('.scenario-metrics').innerText(),/较基准 -/);
  const exported=page.waitForEvent('download');
  await page.locator('#scenarioDownload').click();
  const csv=readFileSync(await (await exported).path(),'utf8');
  assert.match(csv,/折现率 WACC","%","10","9"/);
  assert.match(csv,/敏感性分析/);
  await page.locator('[name=years]').fill('');
  assert.equal(await page.locator('#scenarioInsert').isDisabled(),true);
  assert.equal(await page.locator('#scenarioDownload').isDisabled(),true);
  assert.equal(await page.locator('.scenario-grid').count(),0);
  await page.locator('[name=years]').fill('4');await readyScenario();
  await page.locator('#scenarioInsert').click();
  assert.match(await page.locator('#input').inputValue(),/已有追问[\s\S]*现金流折现[\s\S]*折现率 WACC10%/);
  assert.equal(await page.locator('.msg.assistant').count(),1);
  const files = page.locator('.msg.user [data-question-file]');
  assert.equal(await files.count(),3);
  assert.match(await files.nth(1).innerText(),/甲公司经营简表.xlsx/);
  await files.nth(1).click();
  await page.locator('#dialog').waitFor();
  await page.keyboard.press('Escape');
  const follow = page.locator('[data-follow-files]');
  await follow.click();
  assert.equal(await follow.getAttribute('aria-pressed'),'false');
  assert.equal(await page.locator('[data-chip-id]').count(),0);
  await page.locator('#input').fill('追问尚未读取的单元格');
  assert.equal(await page.locator('#sendBtn').isEnabled(),true);
  assert.deepEqual({errors,requests,outside},{errors:[],requests:[],outside:[]});
} finally { await browser.close(); }
