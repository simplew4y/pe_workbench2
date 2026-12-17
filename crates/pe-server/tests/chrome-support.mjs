import { existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
const require = createRequire(import.meta.url);
let lib = process.env.PE_PLAYWRIGHT_PATH;
if (!lib) {
  try { lib = require.resolve('playwright'); }
  catch { lib = join(homedir(), '.cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright/index.mjs'); }
}
const { chromium } = await import(pathToFileURL(lib).href);
const macChrome='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
export const openChrome=()=>chromium.launch({ headless:true, executablePath:process.env.PE_CHROME_PATH || (existsSync(macChrome) ? macChrome : undefined),
  args:['--disable-background-networking','--disable-component-update','--disable-sync','--no-first-run','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost, EXCLUDE 127.0.0.1'] });

export async function localPage(browser,base){
  const page=await browser.newPage();page.setDefaultTimeout(14000);
  const errors=[],requests=[],outside=[];
  page.on('pageerror',e=>errors.push(String(e)));
  page.on('console',msg=>{if(msg.type()==='error')errors.push(msg.text());});
  page.on('response',r=>{if(r.status()>=400)requests.push([r.status(),r.url()]);});
  await page.route('**/*',route=>{
    const url=new URL(route.request().url());
    if(['http:','https:'].includes(url.protocol) && url.origin!==base){outside.push(url.origin);return route.abort();}
    return route.continue();
  });
  return {page,errors,requests,outside};
}
