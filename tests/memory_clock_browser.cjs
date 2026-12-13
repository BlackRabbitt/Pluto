'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const http = require('node:http');
const { chromium, devices } = require(process.env.PLUTO_PLAYWRIGHT || 'playwright-core');

const source = offset => ({
  source_ref: 'chat:message:'+offset, chat_id: 'chat', message_seq: offset,
  source_kind: 'message', timestamp_ms: offset===31?null:1700000000000+offset*1000,
  observed_at_utc: offset===31?null:new Date(1700000000000+offset*1000).toISOString(),
  preview: 'Verbatim source '+offset, content: 'Verbatim source '+offset, total_chars: 18,
});

const rootBrief = 'fact:5:chat:message:30';
const parentBrief = 'fact:4:chat:message:0';
const archivedRef = 'chat:message:0';
const topic = (key,label) => ({key,label,stage:'standing',versions:1,source_count:1});
const tree = {
  source_count: 32, updated_at_ms: 1700000030000,
  topics: [topic('zebra','Zebra'),topic('bicycle-route','Bicycle route'),topic('bicycle-light','Bicycle light')],
  connections: [
    {key:'deep',depth:5,older_key:'bike-brief',newer_key:'bicycle-light',content:'Fifth level',recall_reference:'fact:9:chat:message:29'},
    {key:'bike-relationship',older_source:archivedRef,current:false,older_key:'bicycle-light',newer_key:'bicycle-route',content:'Both relate to the bicycle.',depth:1,recall_reference:parentBrief},
    {key:'bike-brief',older_key:'bicycle-light',newer_key:'bike-relationship',content:'The bicycle route has new lighting.',depth:2,recall_reference:rootBrief},
  ],
};

(async () => {
  const html = await fs.readFile('src/memory/ui/explorer.html', 'utf8');
  const requested = [];
  const server = http.createServer((request,response) => {
    const url = new URL(request.url, 'http://localhost');
    requested.push(url.pathname+url.search);
    if(url.pathname==='/'){
      response.writeHead(200, {'Content-Type':'text/html'});
      response.end(html);
      return;
    }
    const offset = Number(url.searchParams.get('offset'))||0;
    let data;
    if(url.pathname==='/api/tree') data=tree;
    if(url.pathname==='/api/ltm-progress') data={state:'idle',last_turn:{total:100,summarized:90,extracted:70}};
    if(url.pathname==='/api/sources'){
      assert.equal(url.searchParams.get('order'),'asc');
      data={offset,total:32,sources:Array.from({length:Math.min(30,32-offset)},(_,index)=>source(offset+index)),
        next_offset:offset===0?30:null};
    }
    if(url.pathname==='/api/brief'){
      const ref=url.searchParams.get('ref');
      if([rootBrief,parentBrief].includes(ref)){
        data={recall_reference:ref,depth:ref===rootBrief?2:1,stage:'standing',current:ref===rootBrief,observed_at_utc:source(30).observed_at_utc,
          content:ref===rootBrief?'The bicycle route has new lighting.':'Both relate to the bicycle.',
          parent_references:ref===rootBrief?[parentBrief]:[],source_references:[archivedRef]};
      }
    }
    if(url.pathname==='/api/source') data=source(Number(url.searchParams.get('ref').split(':').at(-1)));
    response.writeHead(data?200:404, {'Content-Type':'application/json'});
    response.end(JSON.stringify(data||{error:'Not found'}));
  });

  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  let browser;
  try {
    browser=await chromium.launch({
      ...(process.env.PLUTO_CHROMIUM&&{executablePath:process.env.PLUTO_CHROMIUM}),
      args:['--no-sandbox'],
    });
    const page=await browser.newPage(devices['iPhone 13']);
    const errors=[];
    page.on('pageerror',error=>errors.push(error.message));
    await page.goto('http://127.0.0.1:'+server.address().port);
    await page.getByText('71–90',{exact:true}).waitFor();
    assert.deepEqual(await page.locator('#coverage b').allTextContents(),['1–70','71–90','91–100']);
    await page.evaluate(()=>renderCoverage({total:6,summarized:2,extracted:5}));
    assert.deepEqual(await page.locator('#coverage b').allTextContents(),['1–2','3–6']);
    await page.evaluate(()=>renderCoverage({total:6,summarized:0,extracted:null}));
    assert.deepEqual(await page.locator('#coverage b').allTextContents(),['1–6']);
    await page.evaluate(()=>refreshLtmProgress());
    const desktop=await browser.newPage({viewport:{width:1280,height:1040}});
    await desktop.goto(page.url());
    await desktop.locator('.archive-record').first().waitFor();
    await desktop.locator('[data-brief="'+rootBrief+'"]').click();
    await desktop.getByText('The bicycle route has new lighting.',{exact:true}).waitFor();
    assert.equal(await desktop.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
    if(process.env.PLUTO_CLOCK_PREVIEW)await desktop.screenshot({path:process.env.PLUTO_CLOCK_PREVIEW});
    await desktop.close();
    const marks=page.locator('.archive-record');
    await marks.first().waitFor();
    assert.deepEqual(await marks.evaluateAll(nodes=>nodes.map(node=>node.dataset.source)),
      Array.from({length:30},(_,index)=>'chat:message:'+index));
    assert.deepEqual(await page.locator('[data-topic]').evaluateAll(nodes=>nodes.map(node=>node.dataset.topic)),
      ['bicycle-light','bicycle-route','zebra']);

    assert.equal(await page.locator('[data-depth="5"]').count(),1);
    await page.locator('[data-brief="'+rootBrief+'"]').focus();
    await page.keyboard.press('Enter');
    await page.getByText('The bicycle route has new lighting.',{exact:true}).waitFor();
    assert.equal(await page.evaluate(()=>document.activeElement.id),'detailTitle');
    assert.equal(await page.locator('line.proof').count(),5);
    await page.getByRole('button',{name:'Open parent memory 1'}).click();
    await page.getByText('Both relate to the bicycle.',{exact:true}).waitFor();
    await page.getByRole('button',{name:'Open original source 1'}).click();
    await page.locator('pre').getByText('Verbatim source 0',{exact:true}).waitFor();
    await page.getByRole('button',{name:'Back',exact:true}).click();
    await page.getByText('Both relate to the bicycle.',{exact:true}).waitFor();
    await page.getByRole('button',{name:'Back',exact:true}).click();
    await page.getByText('The bicycle route has new lighting.',{exact:true}).waitFor();

    await page.locator('#archiveNext').click();
    await page.getByText('Verbatim source 31',{exact:true}).waitFor();
    assert.deepEqual(await marks.evaluateAll(nodes=>nodes.map(node=>node.dataset.source)),['chat:message:30']);
    assert.equal(await page.locator('#archivePrev').isEnabled(),true);
    assert.equal(await page.locator('#archiveNext').isEnabled(),false);
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
    assert.deepEqual(errors,[]);
    assert(requested.includes('/api/brief?ref='+encodeURIComponent(parentBrief)));
    assert(requested.includes('/api/source?ref='+encodeURIComponent(archivedRef)+'&offset=0'));
    console.log('Memory Clock: chronological archive pages, independent topic clustering, keyboard brief → immutable parent → original source → back, and mobile layout passed.');
  }finally{
    await browser?.close();
    await new Promise(resolve=>server.close(resolve));
  }
})().catch(error=>{console.error(error);process.exitCode=1});
