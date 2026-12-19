import assert from 'node:assert/strict';
import { openChrome, localPage } from './chrome-support.mjs';

const browser = await openChrome();
try {
  const base = process.argv[2];
  const {page, errors, requests, outside} = await localPage(browser, base);
  await page.setViewportSize({width: 390, height: 844});
  const ready = page.waitForResponse(r => new URL(r.url()).pathname === '/api/sessions' && r.request().method() === 'POST');
  await page.goto(base, {waitUntil:'domcontentloaded'});
  await ready;
  const receiptTests = await page.evaluate(async () => {
    const {messageHTML} = await import('/ui/chat/renderer.js');
    const draft = {role:'assistant',turnId:'sample',text:'文件已保存',status:'completed'};
    const missing = {...draft,workbookCopyMissing:true};
    const file = {applied:true,target:'revised.xlsx',path:'exports/revised.xlsx'};
    return [
      messageHTML(draft),messageHTML(missing),messageHTML({...missing,status:'pending'}),
      messageHTML({...draft,status:'failed',workbookCopy:file}),
      messageHTML({...draft,reportMissing:true}),
    ];
  });
  assert.doesNotMatch(receiptTests[0], /没有成功交付的回执/);
  assert.match(receiptTests[1], /没有成功交付的回执/);
  assert.doesNotMatch(receiptTests[1], / download /);
  assert.equal(receiptTests[2], '');
  assert.match(receiptTests[3], / download .*revised[.]xlsx/);
  assert.match(receiptTests[4], /未生成可下载的报告文件/);
  assert.doesNotMatch(receiptTests[4], / download /);
  const send = async question => {
    await page.locator('#input').fill(question);
    await page.locator('#sendBtn').click();
  };
  const messages = page.locator('.msg.assistant');
  const first = messages.first();
  const check = async () => {
    const notice = first.locator('.answer-caution');
    await notice.waitFor();
    assert.match(await notice.innerText(), /缺少到账凭据/);
    assert.equal(await notice.locator('img').count(), 0);
    assert.equal(await first.locator('.msg-body').count(), 1);
    assert.equal((await first.locator('.answer-disputed').allTextContents()).join(''), '客户会按期付款公司已收齐尾款');
    assert.doesNotMatch(await first.locator('.msg-body').innerText(), /\*\*观察/);
    assert.doesNotMatch(await first.innerText(), /此前断言|遗漏应收|首稿|审校稿/);
    assert.equal(await first.locator('.answer-sources,.msg-report,.audit-changes').count(), 0);
    await page.waitForFunction(() => {
      const n = document.querySelector('.answer-caution').getBoundingClientRect();
      const t = document.querySelector('.thread').getBoundingClientRect();
      return n.top >= t.top && n.bottom <= t.bottom && n.right <= t.right;
    });
  };
  await send('评估客户还款风险。');
  await check();
  await page.reload({waitUntil:'domcontentloaded'});
  await check();
  await first.locator('.answer-caution summary').click();
  assert.match(await first.locator('.answer-caution').innerText(), /也缺少银行流水/);
  await first.locator('.answer-caution summary').click();
  const kept = await page.evaluate(async () => {
    const { renderThread } = await import('/ui/chat/renderer.js');
    const thread = document.querySelector('.thread');
    thread.scrollTop = 220;
    const before = thread.scrollTop;
    renderThread('follow');
    return before > 0 && before === thread.scrollTop;
  });
  assert.ok(kept, '保留用户正在查看的位置');
  await send('继续看合同日期。');
  const retry = page.locator('#liveStatus').filter({hasText:'第 2 次自动重试'});
  await retry.waitFor();
  await page.reload({waitUntil:'domcontentloaded'});
  await retry.waitFor();
  assert.doesNotMatch(await page.locator('.thread').innerText(), /仍需检查|incomplete/);
  await messages.nth(1).locator('.msg-body').filter({hasText:'仍需检查实际还款日期'}).waitFor();
  assert.equal(await page.locator('.answer-caution').count(), 1);
  await send('这次要停下来。');
  await page.locator('#liveStatus').filter({hasText:'自动重试'}).waitFor();
  await page.locator('#stopBtn').click();
  await messages.nth(2).filter({hasText:'已停止'}).waitFor();
  await send('检查付款进度。');
  await messages.nth(3).filter({hasText:'API 密钥'}).waitFor();
  assert.equal(await messages.count(), 4);
  assert.doesNotMatch(await page.locator('.thread').innerText(), /停止后不应|incomplete|finish_reason/);
  await send('核对验收资料。');
  const edited = messages.nth(4);
  await edited.locator('.answer-local').filter({hasText:'本地复核'}).waitFor();
  assert.equal(await edited.locator('.answer-caution,.answer-disputed').count(), 0);
  assert.equal(await edited.locator('.msg-body').count(), 1);
  assert.match(await edited.locator('.msg-body').innerText(), /需要取得客户最新的验收单/);
  assert.doesNotMatch(await edited.innerText(), /旧的判断|遗漏应收|首稿|审校稿/);
  await page.reload({waitUntil:'domcontentloaded'});
  await edited.locator('.answer-local').filter({hasText:'本地复核'}).waitFor();
  assert.equal(await edited.locator('.answer-caution,.answer-disputed').count(), 0);
  assert.equal(await edited.locator('.msg-body').count(), 1);
  assert.match(await edited.innerText(), /需要取得客户最新的验收单/);
  assert.doesNotMatch(await edited.innerText(), /旧的判断|遗漏应收|首稿|审校稿/);
  await send('客户收到货了吗？');
  const resolved = messages.nth(5);
  await resolved.locator('.answer-local').filter({hasText:'逐项复核'}).waitFor();
  await send('判断上月的签收情况。');
  const disputed = messages.nth(6);
  await disputed.locator('.answer-caution').filter({hasText:'发货记录不能证明收货'}).waitFor();
  await send('再查回款情况。');
  const unavailable = messages.nth(7);
  const verifyEdits = async () => {
    await unavailable.locator('.answer-caution').filter({hasText:'逐项复核未完成'}).waitFor();
    assert.equal(await resolved.locator('.answer-caution,.answer-disputed').count(), 0);
    assert.match(await resolved.innerText(), /是否签收仍需客户确认/);
    assert.match(await resolved.locator('.answer-local').getAttribute('title'), /未重新审校整篇/);
    assert.equal(await disputed.locator('.answer-caution li').count(), 1);
    assert.equal(await disputed.locator('.answer-disputed').innerText(), '客户已经签收');
    assert.match(await disputed.innerText(), /仍有 1 项需核对/);
    assert.match(await unavailable.locator('.msg-body').innerText(), /需查应收余额与库龄/);
    assert.equal(await unavailable.locator('.answer-disputed').count(), 0);
    for (const item of [resolved, disputed, unavailable]) {
      assert.equal(await item.locator('.msg-body').count(), 1);
      assert.doesNotMatch(await item.innerText(), /checks|旧稿|未给用户|已注明期间|缺少签收凭据|遗漏应收|无法确认的原稿/);
    }
  };
  await verifyEdits();
  await page.reload({waitUntil:'domcontentloaded'});
  await verifyEdits();
  assert.deepEqual({errors,requests,outside}, {errors:[],requests:[],outside:[]});
} finally { await browser.close(); }
