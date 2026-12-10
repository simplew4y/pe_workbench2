import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { openChrome, localPage } from './chrome-support.mjs';

const [base, pdf, book] = process.argv.slice(2);
const official='https://www1.hkexnews.hk/listedco/listconews/sehk/2025/0408/2025040800668_c.pdf';
const browser=await openChrome();
try {
  const {page,errors,requests,outside}=await localPage(browser,base);
  const ready=page.waitForResponse(r=>new URL(r.url()).pathname==='/api/sessions' && r.request().method()==='POST');
  await page.goto(base,{waitUntil:'domcontentloaded'});await ready;
  await page.locator('#fileInput').setInputFiles([
    {name:'brief.pdf',mimeType:'application/pdf',buffer:readFileSync(pdf)},
    {name:'甲公司经营简表.xlsx',mimeType:'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',buffer:readFileSync(book)},
    {name:'来源.txt',mimeType:'text/plain',buffer:Buffer.from('公告链接 '+official)}
  ]);
  await page.locator('#input').fill('请分析应收风险，引用附件物理页。');await page.locator('#sendBtn').click();
  await page.locator('.verify-async_pending').waitFor();assert.match(await page.locator('.msg.assistant .msg-body').last().innerText(),/核对客户回款/);
  console.log('pending visible');
  await page.locator('.verify-reviewed').waitFor();
  const row=page.locator('.msg.assistant').last();assert.match(await row.innerText(),/已按核验结果更新/);
  assert.match(await row.locator('.msg-body').innerText(),/存货库龄/);
  const drawer=row.locator('details.verification-trace');assert.equal(await drawer.getAttribute('open'),null);
  await drawer.locator(':scope > summary').click();assert.match(await drawer.innerText(),/退回 → 通过/);assert.match(await drawer.innerText(),/读取 PDF/);assert.match(await drawer.innerText(),/模型调用 5 次/);
  const sources=row.locator('.answer-sources');
  const link=sources.locator('a');assert.equal(await link.getAttribute('href'),official);assert.equal(await link.getAttribute('target'),'_blank');
  await sources.locator('button[data-locator="IS!B2"]').click();
  await page.locator('#dPreview .cited-cell').waitFor();assert.equal(await page.locator('#dPreview .cited-cell').innerText(),'100');
  await page.locator('#dClose').click();
  await sources.locator('button[data-locator="p.1"]').click();
  await page.waitForSelector('#dPreview iframe[src*="#page=1"]');assert.match(await page.locator('#dPreview').innerText(),/第 1 页/);
  await page.locator('#dClose').click();await page.reload({waitUntil:'domcontentloaded'});await page.locator('.verify-reviewed').waitFor();
  assert.match(await page.locator('.msg.assistant .msg-body').last().innerText(),/存货库龄/);
  assert.deepEqual({errors,requests,outside},{errors:[],requests:[],outside:[]});
} finally { await browser.close(); }
