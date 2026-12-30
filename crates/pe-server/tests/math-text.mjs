// Run with node crates/pe-server/tests/math-text.mjs. No server, model or network.
import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
import {openChrome} from './chrome-support.mjs';

const browser = await openChrome();
try {
  const page = await browser.newPage();
  const unexpected = [];
  page.on('pageerror', e => unexpected.push(String(e)));
  await page.route('**/*', route => {
    const url = new URL(route.request().url());
    if (url.origin === 'http://127.0.0.1') {
      if (url.pathname === '/') return route.fulfill({
        contentType: 'text/html',
        body: '<meta charset="utf-8"><script src="/vendor/marked.umd.js"></script><main></main>',
      });
      if (/^\/(?:ui\/[\w/-]+|vendor\/marked\.umd)\.js$/.test(url.pathname)) {
        const path = fileURLToPath(new URL('../../../web' + url.pathname, import.meta.url));
        return route.fulfill({path, contentType: 'text/javascript'});
      }
    }
    unexpected.push(url.href);
    return route.abort();
  });
  await page.goto('http://127.0.0.1/');
  const render = (text, overrides = {}) => page.evaluate(async ({text, overrides}) => {
    const {messageHTML} = await import('/ui/chat/renderer.js');
    const root = document.querySelector('main');
    root.innerHTML = messageHTML({role: 'assistant', turnId: 'test', status: 'completed', text, ...overrides});
    const body = root.querySelector('.msg-body');
    getSelection().selectAllChildren(body);
    return {
      visible: body.innerText,
      selected: getSelection().toString(),
      strong: [...body.querySelectorAll('strong')].map(e => e.textContent),
      code: [...body.querySelectorAll('code')].map(e => e.textContent),
      links: [...body.querySelectorAll('a')].map(e => e.getAttribute('href')),
      injected: Boolean(body.querySelector('img,script,[onerror],[onclick]')),
      flagged: body.querySelector('mark')?.innerText,
    };
  }, {text, overrides});

  const source = '**年化折算** \\(p_{\\text{基准}}=1{,}250\\times6\\%\\)\n\\[\ny=\\frac{x+1}{(1+r)^{12}}\\approx\\mathbf{2.03}\\text{吨}\n\\]\n以实测为准。';
  const result = await render(source);
  assert.equal(result.visible, '年化折算 p_基准=1,250×6%\n\ny=((x+1) ÷ ((1+r)^12))≈2.03吨\n\n以实测为准。');
  assert.equal(result.selected, result.visible);
  assert.equal((await render('$$\\sqrt{25} \\leq 10$$\n\n折损 $8\\times4=32$')).visible, '√(25) ≤ 10\n\n折损 8×4=32');
  assert.equal((await render('λ \\(v=\\frac{\\frac{a}{b}}{c}\\)')).visible, 'λ v=((a ÷ b) ÷ c)');
  const money = '$19.50-$33.75，以及 $F$6+$G$7、$B2/$C2。';
  assert.equal((await render(money)).visible, money);
  const literal = '\\(x\\times y\\)';
  const code = await render('\x60' + literal + '\x60 [链接](https://example.org/)\n\n~~~tex\n' + literal + '\n~~~');
  assert.deepEqual(code.code, [literal, literal+'\n']);
  assert.deepEqual(code.links, ['https://example.org/']);
  assert.equal((await render('\\[P8\\]、\\$A\\$2、\\\\(2+3\\\\)')).visible, '[P8]、$A$2、\\(2+3\\)');
  assert.equal((await render(literal, {role: 'user'})).visible, literal);
  for (const unsafe of ['\\(a=\\text{<img src=x onerror=alert(1)>}\\)', '$$\\unknown{<script>throw 1</script>}$$']) {
    const row = await render(unsafe);
    assert.equal(row.injected, false);
    assert.match(row.visible, /<img|<script/);
  }
  for (const raw of ['\\(x=\\frac{5}\\)', '$$\\unhandled{X}$$']) assert.equal((await render(raw)).visible, raw);
  const review = await render('待核对的数字 \\(25\\times8=201\\)', {
    status: 'partial', verificationStatus: 'needs_review',
    reviewNotice: {title: '核对', items: [{quotes: ['201'], detail: '请核对。'}]},
  });
  assert.equal(review.flagged, '201');
  assert.equal(review.visible, '待核对的数字 25×8=201');
  const quoted = '\\(a\\times b=c\\)';
  const disputed = {
    status: 'partial', verificationStatus: 'needs_review',
    reviewNotice: {title: '核对', items: [{quotes: [quoted], detail: '请核实记号。'}]},
  };
  assert.equal((await render(quoted, disputed)).flagged, 'a×b=c');
  assert.equal((await render(quoted + ' 或 a×b=c', disputed)).flagged, undefined);
  const weather = await render('预计**-7℃**到**+3℃**，湿度为**65%**左右。');
  assert.equal(weather.visible, '预计-7℃到+3℃，湿度为65%左右。');
  assert.equal(weather.selected, weather.visible);
  assert.deepEqual(weather.strong, ['-7℃', '+3℃', '65%']);
  const label = '**提示：**请携带**（备用）**电池。';
  assert.deepEqual((await render(label)).strong, ['提示：', '（备用）']);
  const flagged = await render(label, {
    ...disputed, reviewNotice: {title: '核对', items: [{quotes: ['备用'], detail: '请核实。'}]},
  });
  assert.deepEqual(flagged.strong, ['提示：', '（备用）']);
  assert.equal(flagged.flagged, '备用');
  const plain = '**示例：**保留';
  const literals = await render('\\*\\*示例：\\*\\*保留\n\n\x60' + plain + '\x60\n\n~~~\n' + plain + '\n~~~', disputed);
  assert.deepEqual(literals.strong, []);
  assert.deepEqual(literals.code, [plain, plain + '\n']);
  assert.equal((await render(label, {role:'user'})).visible, label);
  assert.deepEqual((await render('**正常**、***嵌套***；余下**+待续')).strong, ['正常', '嵌套']);
  assert.deepEqual((await render('见[说明](https://example.org/**raw**/)。')).links, ['https://example.org/**raw**/']);
  assert.deepEqual(unexpected, []);
  console.log('chat math rendering and text selection passed');
} finally {
  await browser.close();
}
