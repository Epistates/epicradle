// node tests/dashboard.cjs /path/to/epicradle (Node 24 + jsdom)
'use strict';
const { spawn } = require('node:child_process');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: pause } = require('node:timers/promises');

async function check() {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'epicradle-web-'));
  const workspace = path.join(home, 'project');
  fs.mkdirSync(workspace);
  const file = path.join(workspace, 'example.txt');
  fs.writeFileSync(file, 'original\n');
  const studio = require('node:http').createServer((_req, res) => {
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify({ models: ['audit-model', 'planner'].map(key => ({ key, loaded_instances: [] })) }));
  });
  await new Promise(resolve => studio.listen(0, '127.0.0.1', resolve));
  const studioUrl = 'http://127.0.0.1:' + studio.address().port;
  const server = spawn(process.argv[2] || 'epicradle', [
    'web', '--model', 'lmstudio/audit-model', '--workspace', workspace, '--data-dir', path.join(home, 'data'), '--bind', '127.0.0.1:0',
  ], { env: { PATH: process.env.PATH, HOME: home, LMSTUDIO_URL: studioUrl, NO_COLOR: '1' } });
  let dom;
  const sockets = [];
  let closing = false;
  const expectedLogs = new Set();
  try {
    const dashboard = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error('Server startup timeout')), 15000);
      server.once('error', reject);
      for (const stream of [server.stdout, server.stderr]) {
        stream.on('data', data => {
          const match = data.toString().match(/http:\/\/127\.0\.0\.1:\d+\/#token=[a-zA-Z0-9_-]+/);
          if (match) { clearTimeout(timer); resolve(new URL(match[0])); }
        });
      }
    });
    if (process.argv.includes('--browser')) {
      await require('./browser.cjs')({ dashboard, workspace, server });
      return;
    }
    const { JSDOM } = require('jsdom');
    const token = dashboard.hash.slice(7);
    const html = await (await fetch(dashboard.origin)).text();
    dom = new JSDOM(html, { url: dashboard.origin, runScripts: 'outside-only', pretendToBeVisual: true });
    const { window } = dom;
    const doc = window.document;
    const el = selector => doc.querySelector(selector);
    const errors = [];
    const requests = [];
    window.addEventListener('error', e => errors.push(e.message));
    let testingOfflineTurn = false;
    let simulatingDisconnect = false;
    // Only filter the browser console mirror, not Dev Console entries or jsdom errors.
    for (const level of ['warn', 'error']) {
      const forward = window.console[level].bind(window.console);
      window.console[level] = (source, message, ...rest) => {
        if (closing && (source === '[epicradle:api]' || source === '[epicradle:models]')
            && /network error: fetch failed|Cannot reach epiCradle/.test(message)) return;
        if (source === '[epicradle:api]' && /^GET \/api\/snapshot -> 401 /.test(message) && requests.length === 1) {
          expectedLogs.add('invalid login');
        } else if (!studio.listening && ['[epicradle:api]', '[epicradle:runtime]', '[epicradle:models]'].includes(source)
            && (/could not reach the model server `lmstudio@office`/.test(message)
              || (testingOfflineTurn && source === '[epicradle:runtime]' && /^Turn failed in session .*: the turn failed \(id /.test(message)))) {
          expectedLogs.add('offline mock provider');
        } else if (source === '[epicradle:api]' && /^POST \/api\/questions\/shared\/answer\?project=first -> HTTP 503 .*Please retry answer/.test(message)) {
          expectedLogs.add('answer retry');
        } else if (simulatingDisconnect && source === '[epicradle:ws]' && /^Disconnected \(code=1006\), reconnecting/.test(message)) {
          expectedLogs.add('reconnect');
        } else {
          forward(source, message, ...rest);
        }
      };
    }
    window.matchMedia = () => ({ matches: true, addEventListener() {} });
    window.WebSocket = class extends WebSocket {
      constructor(...args) { super(...args); sockets.push(this); }
    };
    window.fetch = (route, options) => {
      const url = new URL(route, dashboard);
      assert.equal(url.origin, dashboard.origin);
      requests.push(url);
      return fetch(url, options);
    };
    const wait = async (fn, name) => {
      for (let i = 0; i < 200; i++) {
        if (fn()) return;
        await pause(25);
      }
      const diagnostics = {
        requests: requests.length,
        connection: el('#ws-status')?.textContent,
        attentionCards: doc.querySelectorAll('.attention-grid > *').length,
        questions: doc.querySelectorAll('.question-card').length,
        errors,
        lastToast: el('#toast-root')?.lastElementChild?.textContent.slice(0, 240),
      };
      throw Error(`Timeout waiting for ${name}\n${JSON.stringify(diagnostics, null, 2)}`);
    };
    const click = selector => { assert.ok(el(selector), selector); el(selector).click(); };
    const login = value => {
      el('#auth-token-input').value = value;
      el('#auth-form').requestSubmit();
    };
    const js = await (await fetch(el('script[src]').src)).text();
    window.eval(js);
    login('invalid');
    await wait(() => el('#auth-error').textContent, 'token rejection');
    assert.ok(!el('#auth-gate').classList.contains('hidden'));
    assert.equal(window.sessionStorage.getItem('epicradle_web_token'), null);
    assert.equal(requests.length, 1);
    login(token);
    await wait(() => el('#ws-status').textContent.includes('Live') && el('#project-list').children.length, 'live dashboard');
    assert.equal(el('#auth-token-input').value, '');
    await wait(() => requests.some(url => url.pathname === '/api/knowledge'), 'full manual login initialization');
    const studioChip = '#settings-providers-grid [data-provider-id="lmstudio"]';
    click('#open-settings-btn');
    await wait(() => el(studioChip + ' .led-ok') && el('#cfg-model-default').textContent.includes('audit-model'), 'local model listing');
    assert.ok(el('#header-model').textContent.startsWith('Model · ') && el('#header-model').textContent.includes('audit-model'));
    click('#studio-add');
    el('#studio-servers input').value = 'office';
    el('#studio-servers input[type=url]').value = studioUrl + '/v1';
    el('#settings-form').requestSubmit();
    await wait(() => el('#settings-modal').classList.contains('hidden'), 'save named server');
    click('#open-settings-btn');
    await wait(() => el('#cfg-prov-default option[value="lmstudio@office"]'), 'named server');
    click('#cfg-single-model-mode');
    const coder = el('#cfg-prov-coder');
    coder.value = 'lmstudio@office';
    coder.dispatchEvent(new window.Event('change', { bubbles: true }));
    const remote = 'lmstudio@office/audit-model';
    el('#cfg-class-coder').value = remote;
    assert.equal(el('#cfg-class-coder').value, remote);
    assert.ok(el('#role-model-specs option[value="' + remote + '"]'));
    el('#cfg-role-lite').value = 'lmstudio/audit-model';
    el('#cfg-role-reviewer').value = remote;
    el('#settings-form').requestSubmit();
    await wait(() => el('#settings-modal').classList.contains('hidden'), 'save roles');
    const saved = JSON.parse(fs.readFileSync(path.join(home, 'data/config.json')));
    assert.equal(saved.providers.lmstudio_servers.office, studioUrl + '/v1');
    assert.equal(saved.model_classes.coder, remote);
    assert.equal(saved.model_classes.lite, 'lmstudio/audit-model');
    assert.equal(saved.model_classes.reviewer, remote);
    const previousReviewer = el('#cfg-role-reviewer');
    click('#open-settings-btn');
    await wait(() => el('#cfg-role-reviewer') !== previousReviewer && el('#cfg-role-reviewer')?.value === remote && el('#cfg-class-coder').value === remote, 'reload roles');
    // Sharing a provider with the orchestrator must not turn an explicit Coder into an inherited one.
    const sharedReviewer = el('#cfg-role-reviewer');
    const orch = el('#cfg-prov-orchestrator');
    orch.value = 'lmstudio@office';
    orch.dispatchEvent(new window.Event('change', { bubbles: true }));
    el('#cfg-class-orchestrator').value = 'lmstudio@office/planner';
    el('#settings-form').requestSubmit();
    await wait(() => el('#settings-modal').classList.contains('hidden'), 'save shared provider');
    click('#open-settings-btn');
    await wait(() => el('#cfg-role-reviewer') !== sharedReviewer
      && el('#cfg-class-orchestrator').value === 'lmstudio@office/planner'
      && el('#cfg-class-coder').value === remote, 'reload shared provider');
    assert.equal(el('#cfg-prov-coder').value, 'lmstudio@office');
    orch.value = 'lmstudio';
    orch.dispatchEvent(new window.Event('change', { bubbles: true }));
    assert.equal(el('#cfg-class-coder').value, remote);
    studio.close();
    studio.closeAllConnections();
    click('#settings-discover-btn');
    el(studioChip).focus();
    await wait(() => el(studioChip)?.textContent.includes('none found'), 'provider disconnect');
    assert.equal(doc.activeElement, el(studioChip), 'refresh keeps focus on the same provider');
    assert.ok(!el(studioChip + ' .led-ok'));
    assert.ok(!el('#cfg-model-default').textContent.includes('[local]'));
    click('#close-settings-modal');
    click('#toggle-nav');
    click('[data-view="inspector"]');
    await wait(() => el('.workspace-summary'), 'workspace');
    click('[data-inspector-tab="policy"]');
    const trust = '#workspace-trust-card [data-action="workspace-trust"]';
    await wait(() => el(trust)?.textContent === 'Trust workspace', 'initial trust state');
    click(trust);
    await wait(() => el(trust)?.textContent === 'Revoke trust', 'trust committed');
    const manifest = path.join(workspace, '.epicradle/plugins/formatter/plugin.toml');
    fs.mkdirSync(path.dirname(manifest), { recursive: true });
    fs.writeFileSync(manifest, '# new manifest');
    click('#refresh-btn');
    await wait(() => el('#workspace-trust-card')?.textContent.includes('plugin.toml (added)'), 'trust reset without taint');
    assert.equal(el(trust).textContent, 'Trust workspace');
    fs.unlinkSync(manifest);
    click('#refresh-btn');
    await wait(() => el(trust)?.textContent === 'Revoke trust', 'restored workspace');
    click(trust);
    await wait(() => el(trust)?.textContent === 'Trust workspace', 'trust revoked');
    for (const name of ['crew', 'artifacts', 'missions', 'mcp', 'policy', 'knowledge', 'inbox']) {
      click('[data-inspector-tab="' + name + '"]');
      assert.ok(el('[data-inspector-tab="' + name + '"][aria-pressed=true]'), name);
    }
    click('[data-action="fetch-briefing"]');
    await wait(() => el('[data-action="close-briefing"]'), 'briefing');
    click('[data-inspector-tab="workspace"]');
    click('[data-project-command="/new"]');
    await wait(() => el('#chat-meter-pill'), 'session meter');
    assert.match(el('#chat-meter-pill').textContent, /context 0 · 0\.0% · \$0\.0000/);
    assert.match(el("#chat-meter-pill").title, /Estimated 0 of/);
    assert.ok(!el('#main-panel').textContent.includes('Model Ready'));
    // First run: the first screen says what to do, and each step is one click away.
    assert.match(el('.onboarding-card').textContent, /Type a prompt/);
    for (const action of ['settings', 'project', 'focus-input']) assert.ok(el('[data-onboard-action="' + action + '"]'), action);
    assert.ok(el('.starter-chip'), 'example prompts');
    click('[data-view="inspector"]');
    click('[data-project-command="/checkpoint"]');
    el('#app-dialog-input').value = '<test-label>';
    click('#app-dialog-confirm');
    await wait(() => el('[data-cp-preview-seq]'), 'checkpoint');
    assert.ok(el('#drawer-body').textContent.includes('<test-label>'));
    assert.ok(!el('test-label'));
    fs.writeFileSync(file, 'changed\n');
    click('[data-cp-preview-seq]');
    await wait(() => el('.checkpoint-preview-box')?.textContent.includes('example.txt'), 'diff preview');
    assert.equal(fs.readFileSync(file, 'utf8'), 'changed\n');
    click('#toggle-drawer-btn');
    const save = async (type, fields, verify) => {
      click('[data-record="' + type + '"]');
      const first = Object.keys(fields)[0];
      if (first) await wait(() => el('#record-form [name="' + first + '"]'), type + ' form');
      for (const [key, value] of Object.entries(fields)) {
        el('#record-form [name="' + key + '"]').value = value;
      }
      el('#record-form').requestSubmit();
      await wait(() => el('#record-modal').classList.contains('hidden') && verify(), type);
    };
    await save('budget', { max_usd: '5', max_turns: '9', max_output_tokens: '6000' },
      () => el('#main-panel').textContent.includes('output cap 6000'));
    click('[data-inspector-tab="crew"]');
    await save('crewmates', { slug: 'audit', display_name: 'Audit', role: 'Reviews plans' },
      () => el('[data-slug="audit"]'));
    await save('memory', { key: 'fixture', content: 'A test observation' },
      () => el('#main-panel').textContent.includes('A test observation'));
    click('[data-inspector-tab="missions"]');
    // With no checklist epiCradle asks the model to plan the mission. The test provider is
    // disconnected, so the form must stay open and say why, in words the user can act on.
    click('[data-record="missions"]');
    for (const [key, value] of Object.entries({ slug: 'review', title: 'Review', goal: 'Check the project' })) {
      el('#record-form [name="' + key + '"]').value = value;
    }
    el('#record-form').requestSubmit();
    await wait(() => el('#record-form [role=alert]')?.textContent.startsWith('Planning failed:'), 'planning error');
    assert.match(el('#record-form [role=alert]').textContent, /epiCradle could not reach the model server `lmstudio@office`/);
    assert.match(el('#record-form [role=alert]').textContent, /Provider said: .*\. Or write the steps/);
    assert.match(el('#record-form [role=alert]').textContent, /write the steps yourself in the checklist/);
    assert.doesNotMatch(el('#record-form [role=alert]').textContent, /internal error|tool error/);
    assert.ok(!el('#record-modal').classList.contains('hidden'));
    assert.equal(el('[data-slug="review"]'), null);
    await save('missions', { slug: 'review', title: 'Review', goal: 'Check the project', checklist: '- [ ] Read the code\n- [ ] Report' },
      () => el('[data-slug="review"]'));
    // The scratch chat that carried the planning call is archived, not left in the chat list.
    const chatTitles = [...doc.querySelectorAll('.session-row-title')].map(n => n.textContent);
    assert.ok(chatTitles.length > 0);
    assert.ok(!chatTitles.some(title => title.includes('Plan: Review')), chatTitles.join(' | '));
    await save('schedules', { slug: 'daily', title: 'Daily', interval_secs: '86400', prompt_template: 'Report status' },
      () => el('[data-slug="daily"]'));
    click('[data-action="schedule-state"]');
    await wait(() => el('[data-next="resume"]'), 'pause schedule');
    click('[data-inspector-tab="artifacts"]');
    await save('artifacts', { slug: 'notes', title: 'Report', content: 'Report text' },
      () => el('[data-action="inspect-artifact"]'));
    click('[data-action="inspect-artifact"]');
    await wait(() => el('#main-panel').textContent.includes('Report text'), 'read report');
    click('[data-inspector-tab="xray"]');
    const slider = el('#xray-slider');
    slider.value = slider.min;
    slider.dispatchEvent(new window.Event('input', { bubbles: true }));
    assert.equal(slider, el('#xray-slider'));
    el('#session-search input').value = 'fixture';
    el('#session-search').requestSubmit();
    await wait(() => el('[data-hit]'), 'session search');
    const sequence = el('[data-hit]').dataset.seq;
    click('[data-hit]');
    await wait(() => el('#xray-event').textContent.includes('fixture'), 'matched event');
    assert.equal(el('#xray-slider').value, sequence);
    click('#open-cmd-palette-btn');
    const input = el('#cmd-palette-input');
    const first = el('.cmd-item.active');
    input.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    assert.ok(first.isConnected && !first.classList.contains('active'));
    input.value = 'epicradle policy sign';
    input.dispatchEvent(new window.Event('input'));
    click('.cmd-item.active');
    assert.ok(el('#cli-reference').textContent.includes('epicradle policy sign --help'));
    click('#close-help-modal');
    // The test provider is disconnected. Even a failed turn has a pre-turn
    // checkpoint, and no individual tool snapshots to fall back to.
    click('[data-view="inspector"]');
    click('[data-inspector-tab="workspace"]');
    click('[data-project-command="/new"]');
    await wait(() => el('#chat-input'), 'chat input');
    testingOfflineTurn = true;
    const prompt = 'Try the rewind picker';
    el('#chat-input').value = prompt;
    el('#chat-form').requestSubmit();
    await wait(() => el('#chat-messages')?.textContent.includes(prompt) &&
      el('#chat-stop-btn')?.classList.contains('hidden'), 'finished turn');
    // A provider that cannot be reached says what happened and offers the next step.
    await wait(() => el('#chat-messages .msg-system [data-outcome-action]'), 'error with a next step');
    assert.match(el('#chat-messages .msg-system').textContent, /could not reach the model server `lmstudio@office`/);
    assert.equal((el('#chat-messages .msg-system').textContent.match(/could not reach the model server/g) || []).length, 1);
    assert.ok(!/transient upstream|\bULID\b/.test(el('#chat-messages .msg-system strong').textContent));
    await wait(() => el('#toast-root [data-outcome-action]'), 'error toast with a next step');
    testingOfflineTurn = false;
    fs.writeFileSync(file, 'after fixture\n');
    click('#chat-rewind-btn');
    await wait(() => el('#app-dialog-message select'), 'rewind prompts');
    assert.ok(el('#app-dialog-message select').textContent.includes(prompt));
    click('#app-dialog-confirm');
    await wait(() => el('#chat-input')?.value === prompt, 'restored draft');
    assert.equal(fs.readFileSync(file, 'utf8'), 'changed\n');
    // Inject the same start event sent over the live worker channel. Keep the parent draft.
    const sid = requests.findLast(url => url.pathname.endsWith('/events')).pathname.split('/').at(-2);
    const previousFetch = window.fetch;
    window.fetch = (route, options) => String(route).includes('/sessions/fixture-worker/events')
      ? Promise.resolve(Response.json([
        { seq: 1, kind: { type: 'turn_started', user_prompt: 'worker task' } },
        { seq: 2, kind: { type: 'tool_call_completed', tool_name: 'shell', output: {is_error:true, content:'Approval unavailable'} } },
        { seq: 3, kind: { type: 'turn_completed', finish_reason: 'stop' } },
      ])) : previousFetch(route, options);
    window.HTMLDialogElement.prototype.showModal ||= function () { this.open = true; };
    for (const kind of [{type:'turn_started', user_prompt:'Review'}, {type:'subagent_started',child_session_id:'fixture-worker',role:'lite',task:'Check imports'}]) {
      sockets.at(-1).onmessage({data: JSON.stringify({type:'event',envelope:{session_id:sid,kind}})});
    }
    await wait(() => el('[data-worker-activity]'), 'worker link');
    click('[data-worker-activity]');
    await wait(() => el('.worker-activity')?.textContent.includes('Approval unavailable'), 'child tool errors');
    assert.equal(el('#chat-input').value, prompt);
    window.HTMLDialogElement.prototype.close ||= function () {
      this.open = false;
      this.dispatchEvent(new window.Event('close'));
    };
    click('.worker-activity [data-close]');
    const key = (node, value, opts = {}) => node.dispatchEvent(new window.KeyboardEvent('keydown',
      {key:value, bubbles:true, cancelable:true, ...opts}));
    let copied = '', jumped = '';
    Object.defineProperty(window.navigator, 'clipboard', { value: { writeText: async text => { copied = text; } } });
    window.HTMLElement.prototype.scrollIntoView = function () { jumped = this.textContent; };
    const reply = 'Found three callers.\n\n```mermaid\nflowchart LR\nA --> B\n```';
    const bigOutput = 'x'.repeat(39997) + 'END';
    const history = [
      { type:'turn_started', user_prompt:'Locate callers' },
      { type:'assistant_message', message:{content:[{type:'text', text:reply}]} },
      { type:'turn_completed', finish_reason:'stop' },
      { type:'turn_started', user_prompt:'Review imports' },
      ...['a','b'].flatMap(id => [
        {type:'tool_call_requested',call:{id,name:'session_read',arguments:{wait_ms:30000}}},
        {type:'tool_call_completed',call_id:id,tool_name:'session_read',duration_ms:30006,output:{content:'Waiting for worker',is_error:false}},
      ]),
      {type:'tool_call_requested',call:{id:'big',name:'read_file',arguments:{path:'big.log'}}},
      {type:'tool_call_completed',call_id:'big',tool_name:'read_file',duration_ms:4,output:{content:bigOutput,is_error:false}},
      { type:'subagent_started', child_session_id:'fixture-worker', role:'lite', task:'Check imports' },
      { type:'swarm_graph_started', dag_id:'graph', title:'Inspect code', nodes:[{id:'root',title:'Read files'}] },
      { type:'swarm_node_updated', dag_id:'graph', node_id:'root', status:'completed' },
      { type:'turn_completed', finish_reason:'stop' },
    ].map((kind, i) => ({ seq: i+1, kind }));
    const childFetch = window.fetch;
    let manualRuns = 0;
    window.fetch = async (route, options) => {
      if (String(route).includes('/api/snapshot')) {
        const snapshot = await (await childFetch(route,options)).json();
        const parent = snapshot.session_board.find(row => row.session.id === sid);
        if (parent) Object.assign(parent, {state:'working', active_children:2});
        return Response.json(snapshot);
      }
      if (String(route).includes('/sessions/' + sid + '/swarm')) {
        if (options?.method === 'POST') manualRuns++;
        return Response.json({ events: history, workers:[{session:{id:'fixture-worker',model:'local/team'},state:'working'}] });
      }
      if (String(route).includes('/sessions/' + sid + '/events')) return Response.json({events:history});
      return childFetch(route,options);
    };
    const pid = requests.findLast(url => url.pathname.endsWith('/events')).searchParams.get('project');
    sockets.at(-1).onmessage({data: JSON.stringify({type:'turn_finished',project_id:pid,session_id:sid})});
    await wait(() => el('[data-prompt-seq="4"]'), 'persisted prompts');
    key(el('#chat-input'),'ArrowUp',{altKey:true});
    assert.match(jumped,/Review imports/);
    click('[data-prompt-step="1"]');
    assert.match(jumped,/Locate callers/);
    key(el('#chat-input'),'p',{ctrlKey:true});
    const filter = el('.chat-prompts input');
    filter.value = 'imports';
    filter.dispatchEvent(new window.Event('input'));
    assert.equal(el('.chat-prompts select').length,1);
    click('.chat-prompts .btn-primary');
    assert.match(jumped,/Review imports/);
    key(el('#chat-input'),'y',{ctrlKey:true});
    assert.equal(copied,reply);
    const text = el('.reply-body');
    const walker = doc.createTreeWalker(text,window.NodeFilter.SHOW_TEXT);
    const node = walker.nextNode();
    window.getSelection().setBaseAndExtent(node,0,node,5);
    click('[data-copy-selection]');
    assert.equal(copied,'Found');
    assert.equal(doc.querySelectorAll('#chat-messages .tool-card').length, 2);
    // Huge tool output renders as a preview with a "show more" step; copying still gives it all.
    const bigCard = [...doc.querySelectorAll('#chat-messages .tool-card')].find(c => c.textContent.includes('big.log'));
    assert.ok(bigCard, 'big tool card');
    assert.equal(bigCard.querySelector('.tool-output').textContent.length, 6000);
    assert.match(bigCard.querySelector('.tool-output-more').textContent, /6,000 of 40,000/);
    bigCard.querySelector('[data-copy-tool="output"]').click();
    assert.equal(copied, bigOutput);
    bigCard.querySelector('[data-tool-more]').click();
    assert.equal(bigCard.querySelector('.tool-output').textContent.length, 30000);
    bigCard.querySelector('[data-tool-more]').click();
    assert.equal(bigCard.querySelector('.tool-output').textContent, bigOutput);
    assert.ok(!bigCard.querySelector('[data-tool-more]'), 'no more button once fully shown');
    const cards = [...doc.querySelectorAll('#chat-messages .tool-card')].filter(c => c !== bigCard);
    assert.equal(cards.length, 1);
    assert.match(cards[0].querySelector('summary').textContent,/×2/);
    cards[0].querySelector('[data-copy-tool="call"]').click();
    assert.equal(JSON.parse(copied).arguments.wait_ms,30000);
    cards[0].querySelector('[data-copy-tool="output"]').click();
    assert.equal(copied,'Waiting for worker');
    cards[0].querySelector('[data-copy-tool="all"]').click();
    assert.match(copied,/session_read[\s\S]*Waiting for worker/);
    click('.chat-header [data-project-command="/mermaid"]');
    await wait(() => el('.chat-swarm [data-count]')?.textContent === '3 / 3','diagram history');
    assert.match(el('.graph-scroll').textContent,/Read files.*completed/);
    click('.chat-swarm [data-next]');
    assert.match(el('.graph-scroll').textContent,/A ──▶ B/);
    click('.chat-swarm [data-source]');
    click('.chat-swarm [data-copy]');
    assert.match(copied,/A --> B/);
    key(el('.chat-swarm'),'ArrowRight');
    click('.chat-swarm [data-source]');
    await wait(() => el('.graph-scroll')?.textContent.includes('local/team'), 'worker model');
    click('.graph-scroll [data-worker-activity]');
    await wait(() => el('.worker-activity')?.textContent.includes('Approval unavailable'), 'nested worker dialog');
    click('.worker-activity [data-close]');
    click('.chat-swarm [data-manual]');
    assert.match(el('#app-dialog-message').textContent, /Try the rewind picker/);
    click('#app-dialog-cancel');
    assert.equal(manualRuns,0);
    assert.equal(el('#chat-input').value,prompt);
    click('#refresh-btn');
    await wait(() => el('#active-turn-pill')?.textContent.includes('2 workers'), 'child activity');
    assert.ok(!el('#chat-send-btn').classList.contains('hidden'), 'background workers allow follow-ups');
    assert.equal(el('#chat-input').value, prompt);
    for (const theme of ['light', 'contrast', 'dark']) {
      click('#toggle-theme-btn');
      assert.equal(doc.documentElement.dataset.theme, theme);
    }
    key(el('#chat-input'),'u',{ctrlKey:true});
    assert.equal(el('#chat-input').value,'');
    assert.ok(el('[data-prompt-seq]'));
    click('#chat-new-btn');
    await wait(() => el('#chat-input')?.value === '' && !el('[data-prompt-seq]'), 'clear to fresh chat');
    key(el('#chat-input'),'ArrowUp');
    assert.equal(el('#chat-input').value,prompt);
    assert.ok(!el('[data-prompt-seq]'));
    key(el('#chat-input'),'ArrowDown');
    assert.equal(el('#chat-input').value,'');
    click('.chat-header [data-project-command="/resume"]');
    await wait(() => el('.resume-chat .graph-task'), 'workspace chat picker');
    let resumeLoaded = false;
    const resumeFetch = window.fetch;
    window.fetch = async (...args) => {
      const response = await resumeFetch(...args);
      if (String(args[0]).includes('/events?include_meter')) resumeLoaded = true;
      return response;
    };
    click('.resume-chat .graph-task');
    await wait(() => el('#chat-messages')?.textContent.includes(prompt) && resumeLoaded, 'resumed saved chat');

    // Commands use the terminal UI's words. Old dashboard names stay as hidden aliases.
    const projectNow = requests.findLast(u => u.searchParams.get('project')).searchParams.get('project');
    const run = async text => {
      click('[data-view="chat"]');
      await wait(() => el('#chat-input'), 'chat input for ' + text);
      el('#chat-input').value = text;
      el('#chat-form').requestSubmit();
    };
    await run('/history');
    await wait(() => el('#xray-slider'), '/history');
    assert.equal(el('[data-inspector-tab="xray"][aria-pressed=true]').textContent, 'History');
    await run('/workspace');
    await wait(() => el('.workspace-summary'), '/workspace alias');
    assert.equal(el('[data-inspector-tab="workspace"][aria-pressed=true]').textContent, 'Overview');
    await run('/xray');
    await wait(() => el('details[open]')?.textContent.includes('What fills the context'), '/xray shows the context');
    await run('/mcp');
    await wait(() => el('[data-inspector-tab="mcp"][aria-pressed=true]'), '/mcp');
    await run('/events');
    await wait(() => el('#drawer-tabs [data-dtab="activity"].active'), '/events opens the activity log');
    await run('/model');
    await wait(() => el('#session-model-form'), '/model opens the model editor');
    assert.ok(el('#session-model-form').textContent.includes('Coder'));
    assert.ok(!/Worker \(Coder\)/.test(el('#session-model-form').textContent));
    click('#open-help-btn');
    const helpCommands = [...doc.querySelectorAll('#help-commands code')].map(c => c.textContent);
    for (const cmd of ['/new', '/model', '/events', '/xray', '/history', '/overview']) assert.ok(helpCommands.includes(cmd), cmd);
    assert.ok(!helpCommands.includes('/clear'), '/clear is a hidden alias of /new');
    click('#close-help-modal');

    // Approval choices say how far they reach, and the tooltip matches what the kernel does.
    await run('/new');
    await wait(() => el('#chat-input') && !el('[data-prompt-seq]'), 'fresh chat');
    sockets.at(-1).onmessage({data: JSON.stringify({type:'approval_requested', project_id: projectNow, approval:
      {call_id:'call-1', tool_name:'shell', risk:'medium', reason:'Run tests', suggested_prefix:'cargo test', project_id: projectNow, requested_at_ms: 1}})});
    await wait(() => el('.approval-banner [data-decision]'), 'approval banner');
    assert.deepEqual([...doc.querySelectorAll('.approval-banner [data-decision]')].map(b => [b.dataset.decision, b.textContent.trim()]), [
      ['allow_once', 'Allow once'],
      ['allow_prefix', 'Allow cargo test … in this chat'],
      ['allow_always', 'Always allow cargo test …'],
      ['allow_session', 'Allow all shell calls in this chat'],
      ['deny', 'Deny'],
      ['deny', 'Deny with reason…'],
    ]);
    assert.equal(doc.querySelectorAll('.approval-banner [data-deny-reason]').length, 1);
    assert.match(el('[data-decision="allow_prefix"]').title, /in this chat only, until the project is closed or epiCradle restarts/);
    assert.match(el('[data-decision="allow_session"]').title, /in this chat, until/);
    el('.approval-banner [data-decision="deny"]').focus();
    sockets.at(-1).onmessage({data: JSON.stringify({type:'approval_resolved', project_id: projectNow, call_id:'call-1'})});
    assert.equal(doc.activeElement, el('#chat-input'), 'resolution returns focus to the prompt');

    // A turn that ends early says why and what to do. Raw reason names never show.
    const currentSid = requests.findLast(u => /\/api\/sessions\/[^/]+\/events/.test(u.pathname)).pathname.split('/').at(-2);
    const realFetch = window.fetch;
    const finishWith = async (reason, expected, extra = []) => {
      window.fetch = async (route, options) => String(route).includes('/sessions/' + currentSid + '/events')
        ? Response.json({events: [
          {seq:1, kind:{type:'turn_started', user_prompt:'Long task'}},
          ...extra,
          {seq:2 + extra.length, kind:{type:'turn_completed', finish_reason: reason}}]})
        : realFetch(route, options);
      sockets.at(-1).onmessage({data: JSON.stringify({type:'turn_finished', project_id: projectNow, session_id: currentSid, finish_reason: reason})});
      await wait(() => expected.test(el('.turn-outcome')?.textContent || ''), reason + ' notice');
    };
    await finishWith('step_limit', /step limit/, [
      {seq:2, kind:{type:'tool_call_requested', call:{id:'d1', name:'shell', arguments:{command:'rm -rf x'}}}},
      {seq:3, kind:{type:'tool_call_completed', call_id:'d1', tool_name:'shell', duration_ms:1, output:{is_error:true, content:'operator denied tool execution'}}},
    ]);
    assert.match(el('.turn-outcome').textContent, /step limit/);
    assert.ok(!el('#chat-messages').textContent.includes('step_limit'));
    assert.ok(el('.turn-outcome [data-outcome-action="continue"]') && el('.turn-outcome [data-outcome-action="steplimit"]'));
    assert.ok(el('.tool-card [data-outcome-action="policy"]'), 'denied call offers the policy view');
    assert.match(el('.tool-card summary').textContent, /denied/);
    click('.turn-outcome [data-outcome-action="steplimit"]');
    await wait(() => !el('#record-modal').classList.contains('hidden'), 'limits editor opens');
    assert.equal(el('#record-title').textContent, 'Chat limits');
    // The step limit is a field of the editor, focused when the notice opened it, with the current value.
    await wait(() => doc.activeElement && doc.activeElement.name === 'max_steps', 'step limit field focused');
    assert.equal(doc.activeElement.value, '100');
    assert.match(el('#record-form').textContent, /Steps per turn \(all chats\)/);
    assert.match(el('#record-form').textContent, /Saved for every chat/);
    // Saving it writes the global setting, and the editor shows it next time.
    doc.activeElement.value = '150';
    el('#record-form').requestSubmit();
    await wait(() => el('#record-modal').classList.contains('hidden'), 'limits editor saves');
    await wait(() => JSON.parse(fs.readFileSync(path.join(home, 'data/config.json'))).max_steps === 150, 'step limit saved to the global settings');
    await finishWith('max_tokens', /cut off at the output limit/);
    assert.match(el('.turn-outcome').textContent, /cut off at the output limit/);
    await finishWith('budget_exceeded', /spending limit/);
    assert.match(el('.turn-outcome').textContent, /spending limit/);
    assert.ok(!el('.turn-outcome [data-outcome-action="continue"]'), 'a spent budget has no Continue');
    window.fetch = realFetch;

    // The Policy view lists this chat's standing approvals and takes them back one at a time.
    let grants = [{kind: 'prefix', tool: 'shell', prefix: 'cargo test'}, {kind: 'tool', tool: 'write_file'}];
    const revoked = [];
    window.fetch = async (route, options) => {
      const url = String(route);
      if (/\/sessions\/[^/]+\/grants\/revoke/.test(url)) {
        const grant = JSON.parse(options.body);
        revoked.push(grant);
        grants = grants.filter(g => JSON.stringify(g) !== JSON.stringify(grant));
        return Response.json({revoked: true});
      }
      if (/\/sessions\/[^/]+\/grants/.test(url)) return Response.json(grants);
      return realFetch(route, options);
    };
    click('[data-view="inspector"]');
    click('[data-inspector-tab="policy"]');
    await wait(() => doc.querySelectorAll('#approval-grants-card [data-action="revoke-grant"]').length === 2, 'grants listed');
    const grantText = el('#approval-grants-card').textContent;
    assert.match(grantText, /cargo test … commands in shell, in this chat/);
    assert.match(grantText, /Every write_file call in this chat/);
    assert.ok(!grantText.includes('TODO') && !grantText.includes('restart epiCradle'));
    el('#approval-grants-card [data-action="revoke-grant"]').click();
    await wait(() => doc.querySelectorAll('#approval-grants-card [data-action="revoke-grant"]').length === 1, 'grant revoked');
    assert.deepEqual(revoked, [{kind: 'prefix', tool: 'shell', prefix: 'cargo test'}]);
    window.fetch = realFetch;
    click('[data-view="chat"]');

    // Long work shows that it is running, and says when it ended.
    window.fetch = async (route, options) => {
      if (String(route).includes('/compact')) {
        await pause(400);
        return Response.json({folded: false, summary: 'Nothing to compact yet: the history is already short.'});
      }
      return realFetch(route, options);
    };
    await run('/compact');
    await wait(() => el('.toast-progress')?.textContent.includes('Compacting history'), 'compact progress');
    await wait(() => !el('.toast-progress') && el('#toast-root').textContent.includes('Nothing to compact yet'), 'compact finished');
    window.fetch = realFetch;

    // No model: keep the prompt, say what to do, and open the model picker from the message.
    window.fetch = async (route, options) => {
      const response = await realFetch(route, options);
      if (!String(route).includes('/api/snapshot')) return response;
      const snapshot = await response.json();
      snapshot.model_name = '';
      snapshot.model_classes = null;
      for (const list of [snapshot.sessions, snapshot.session_board?.map(row => row.session)]) {
        for (const row of list || []) { row.model = ''; row.model_classes = null; }
      }
      return Response.json(snapshot);
    };
    click('#refresh-btn');
    await wait(() => el('#header-model').textContent.includes('No model chosen'), 'model unset');
    const promptRequests = () => requests.filter(u => u.pathname.endsWith('/prompt')).length;
    const before = promptRequests();
    await run('Please help');
    await wait(() => el('#toast-root [data-outcome-action="model"]'), 'no-model message');
    assert.match(el('#toast-root').textContent, /No model is chosen yet/);
    assert.equal(promptRequests(), before);
    assert.equal(el('#chat-input').value, 'Please help');
    click('#toast-root [data-outcome-action="model"]');
    await wait(() => el('#session-model-form'), 'model picker from the message');
    window.fetch = realFetch;
    click('#refresh-btn');
    await wait(() => el('#header-model').textContent.startsWith('Model · '), 'model restored');
    el('#chat-input').value = '';

    // A question from the model is a card with choices and a text box, and it is not an approval.
    const askCard = (callId, question) => sockets.at(-1).onmessage({data: JSON.stringify({type:'approval_requested', project_id: projectNow,
      approval: {call_id: callId, tool_name:'ask_user', risk:'low', reason: question.question, project_id: projectNow, session_id: currentSid, requested_at_ms: 2, question}})});
    const answers = [];
    window.fetch = async (route, options) => {
      const url = new URL(String(route), dashboard);
      if (url.pathname.startsWith('/api/questions/')) {
        answers.push({path: url.pathname, body: JSON.parse(options.body)});
        return Response.json({resolved: true});
      }
      return realFetch(route, options);
    };
    askCard('q-1', {question:'Which database?', multi_select:false,
      options:[{label:'Postgres'}, {label:'SQLite', description:'A file'}]});
    await wait(() => el('.question-card'), 'question card');
    assert.match(el('.question-card').textContent, /QUESTION/);
    assert.match(el('.question-card .question-text').textContent, /Which database\?/);
    assert.deepEqual([...doc.querySelectorAll('.question-card [data-question-option]')].map(b => b.dataset.questionOption), ['Postgres', 'SQLite']);
    assert.ok(!el('.question-card [data-decision]'), 'a question has no approval buttons');
    assert.ok(el('.question-card [data-question-input]') && el('.question-card [data-question-skip]'));
    el('.question-card [data-question-option="SQLite"]').click();
    await wait(() => answers.length === 1, 'choice sent');
    assert.deepEqual(answers[0], {path: '/api/questions/q-1/answer', body: {answer: 'SQLite'}});
    sockets.at(-1).onmessage({data: JSON.stringify({type:'approval_resolved', project_id: projectNow, call_id:'q-1', decision:'answered'})});
    await wait(() => !el('.question-card'), 'question card gone');
    askCard('q-2', {question:'What should the file be called?', multi_select:false, options:[]});
    await wait(() => el('.question-card'), 'free-text question');
    assert.ok(!el('.question-card [data-question-option]'));
    el('.question-card [data-question-send]').click();
    assert.match(el('#toast-root').textContent, /Pick a choice or type an answer/);
    assert.equal(answers.length, 1, 'an empty answer is not sent');
    el('.question-card [data-question-input]').value = 'notes.md';
    el('.question-card [data-question-input]').dispatchEvent(new window.Event('input', {bubbles: true}));
    el('.question-card [data-question-send]').click();
    await wait(() => answers.length === 2, 'typed answer sent');
    assert.deepEqual(answers[1].body, {answer: 'notes.md'});
    sockets.at(-1).onmessage({data: JSON.stringify({type:'approval_resolved', project_id: projectNow, call_id:'q-2', decision:'answered'})});
    askCard('q-3', {question:'Which checks?', multi_select:true, options:[{label:'Lint'}, {label:'Tests'}]});
    await wait(() => el('.question-card [data-question-pick]'), 'multiple choice question');
    el('.question-card [data-question-pick][value="Tests"]').checked = true;
    el('.question-card [data-question-pick][value="Lint"]').checked = true;
    el('.question-card [data-question-send]').click();
    await wait(() => answers.length === 3, 'picked answers sent');
    assert.deepEqual(answers[2].body, {answer: 'Lint, Tests'});
    sockets.at(-1).onmessage({data: JSON.stringify({type:'approval_resolved', project_id: projectNow, call_id:'q-3', decision:'answered'})});
    askCard('q-4', {question:'Tabs or spaces?', multi_select:false, options:[]});
    await wait(() => el('.question-card [data-question-skip]'), 'question to skip');
    el('.question-card [data-question-skip]').click();
    await wait(() => answers.length === 4, 'skip sent');
    assert.deepEqual(answers[3].body, {declined: true});
    sockets.at(-1).onmessage({data: JSON.stringify({type:'approval_resolved', project_id: projectNow, call_id:'q-4', decision:'declined'})});
    window.fetch = realFetch;

    // Attention can contain the same question call id in different projects.
    const pending = [
      {project_id:'other & team', project_name:'Other', project_path:'/other', call_id:'shared', requested_at_ms:3,
        repo_trusted:false, question:{question:'Which checks?', multi_select:true, options:[{label:'Lint'}]}},
      {project_id:projectNow, call_id:'permission', requested_at_ms:2, tool_name:'request_effort', risk:'low', reason:'Increase effort'},
      {project_id:'first', project_name:'First', call_id:'shared', requested_at_ms:1,
        question:{question:'Which branch?', options:[{label:'main'}]}},
    ];
    const posts = [];
    let failAnswer;
    const staleAttention = Promise.withResolvers();
    let attentionRequests = 0;
    window.fetch = async (route, options) => {
      const url = new URL(route, dashboard);
      if (url.pathname === '/api/attention') {
        if (++attentionRequests === 1) return staleAttention.promise;
        return Response.json({total_count:pending.length, approvals:pending});
      }
      if (url.pathname === '/api/board') return Response.json({tasks:[{
        id:'task', project_id:projectNow, title:'Board question', column:'in_progress', owner_bot:'lead',
        pending_approval: pending.find(a => a.project_id === 'worker'),
      }]});
      if (url.pathname.startsWith('/api/questions/')) {
        const project = url.searchParams.get('project');
        posts.push([options.method, url.pathname, url.searchParams.getAll('project'), JSON.parse(options.body)]);
        if (posts.length === 1) return new Promise(resolve => {
          failAnswer = () => resolve(Response.json({error:'Please retry answer'}, {status:503}));
        });
        const index = pending.findIndex(a => a.project_id === project);
        if (index >= 0) pending.splice(index, 1);
        return Response.json({resolved:true});
      }
      return realFetch(route, options);
    };
    // A background refresh can finish after a newer request from opening the queue.
    click('#open-attention-quick-btn');
    click('#open-attention-quick-btn');
    await wait(() => doc.querySelectorAll('.attention-grid .question-card').length === 2, 'mixed Attention queue');
    staleAttention.resolve(Response.json({total_count:0, approvals:[]}));
    await new Promise(setImmediate);
    assert.equal(doc.querySelectorAll('.attention-grid .question-card').length, 2, 'stale refresh erased questions');
    const firstQuestion = () => el('.attention-grid .question-card:first-child');
    const other = () => el('.attention-grid .question-card:last-child');
    assert.match(firstQuestion().textContent, /QUESTION.*First/);
    assert.match(other().textContent, /Other/);
    assert.match(other().textContent, /\/other/);
    assert.ok(el('.attention-grid > :nth-child(2) [data-approve-call="permission"][data-decision="deny"]'));
    assert.ok(el('[data-approve-call="permission"][data-decision="allow_once"]'));
    assert.ok(!el('[data-approve-call="permission"][data-decision="allow_session"]'));
    assert.ok(!el('.question-card :is([data-decision], [data-trust-project])'));
    const stops = [...firstQuestion().querySelectorAll('button, input')];
    assert.deepEqual(stops.map(b => b.textContent.trim()), ['1. main', '', 'Send answer', 'Skip']);
    assert.ok(stops.every(b => b.tabIndex === 0 && !b.disabled));
    assert.match(stops[1].labels[0].textContent, /answer/i);
    other().querySelector('[data-question-pick]').click();
    const field = () => firstQuestion().querySelector('[data-question-input]');
    field().value = 'topic';
    field().dispatchEvent(new window.Event('input', {bubbles:true}));
    field().focus();
    field().setSelectionRange(1, 3);
    const redraw = async () => {
      const before = firstQuestion();
      click('#att-refresh-btn');
      await wait(() => firstQuestion() !== before, 'Attention redraw');
    };
    for (const name of ['edit_file (sibling)', 'web_search', 'web_fetch', 'request_effort']) {
      pending[1].tool_name = name;
      await redraw();
      assert.ok(el('[data-approve-call="permission"][data-decision="allow_once"]'), name);
      assert.ok(!el('[data-approve-call="permission"][data-decision="allow_session"]'), name);
      assert.ok(!el('[data-approve-call="permission"][data-decision="allow_always"]'), name);
    }
    assert.equal(doc.activeElement, field());
    assert.deepEqual([field().value, field().selectionStart, field().selectionEnd], ['topic', 1, 3]);
    assert.equal(other().querySelector('[data-question-input]').value, '');
    assert.ok(other().querySelector('[data-question-pick]').checked);
    const enterAnswer = isComposing => field().dispatchEvent(new window.KeyboardEvent('keydown', {key:'Enter', bubbles:true, isComposing}));
    enterAnswer(true);
    assert.equal(posts.length, 0);
    enterAnswer(false);
    await redraw();
    assert.ok(field().disabled);
    enterAnswer(false);
    assert.equal(posts.length, 1);
    assert.ok(!other().querySelector('[data-question-send]').disabled);
    failAnswer();
    await wait(() => !field().disabled && el('#toast-root').textContent.includes('Please retry answer'), 'retry after failure');
    assert.equal(doc.activeElement, field());
    assert.equal(field().value, 'topic');
    enterAnswer(false);
    await wait(() => !firstQuestion(), 'answered question removed');
    assert.ok(other().querySelector('[data-question-pick]').checked);
    other().querySelector('[data-question-skip]').click();
    await wait(() => !other(), 'skipped question removed');
    pending.push({project_id:'worker', call_id:'board-q', question:{question:'Which branch?', options:[{label:'main'}]}});
    click('#open-board-quick-btn');
    await wait(() => el('.board-card .question-card'), 'Board question');
    assert.ok(!el('.board-card [data-approve-call]'));
    click('.board-card [data-question-option="main"]');
    await wait(() => !el('.board-card .question-card'), 'Board question answered');
    assert.deepEqual(posts, [
      ['POST', '/api/questions/shared/answer', ['first'], {answer:'topic'}],
      ['POST', '/api/questions/shared/answer', ['first'], {answer:'topic'}],
      ['POST', '/api/questions/shared/answer', ['other & team'], {declined:true}],
      ['POST', '/api/questions/board-q/answer', ['worker'], {answer:'main'}],
    ]);
    window.fetch = realFetch;
    click('[data-view="chat"]');

    // The model's checklist sits above the composer: one line, expandable, and live.
    const checklistEvent = items => sockets.at(-1).onmessage({data: JSON.stringify({type:'event', project_id: projectNow,
      envelope: {session_id: currentSid, seq: 90, kind: {type:'checklist_updated', turn_id:'t1', items}}})});
    assert.ok(!el('.checklist-strip'), 'no checklist, no strip');
    checklistEvent([{text:'Map the code', status:'done'}, {text:'Fix the bug', status:'in_progress'}, {text:'Add a test', status:'pending'}]);
    await wait(() => el('.checklist-strip'), 'checklist strip');
    assert.match(el('.checklist-head').textContent, /Checklist 1\/3/);
    assert.match(el('.checklist-current').textContent, /Fix the bug/);
    assert.ok(!el('.checklist-items'), 'collapsed to one line');
    click('[data-checklist-toggle]');
    assert.deepEqual([...doc.querySelectorAll('.checklist-item')].map(li => li.textContent.replace(/\s+/g, ' ').trim()),
      ['✓ Map the code', '▶ Fix the bug', '○ Add a test']);
    checklistEvent([{text:'Map the code', status:'done'}, {text:'Fix the bug', status:'done'}, {text:'Add a test', status:'in_progress'}]);
    await wait(() => /Checklist 2\/3/.test(el('.checklist-head').textContent), 'checklist updates live');
    assert.match(el('.checklist-current').textContent, /Add a test/);
    assert.equal(doc.querySelectorAll('.checklist-item.is-done').length, 2);
    click('[data-checklist-toggle]');
    assert.ok(!el('.checklist-items'));

    // A lost connection says so, and the resync that follows says what it did.
    simulatingDisconnect = true;
    sockets.at(-1).onclose({code: 1006});
    simulatingDisconnect = false;
    assert.match(el('#ws-status').textContent, /Offline/);
    await wait(() => el('#ws-status').textContent.includes('Live') && el('#toast-root').textContent.includes('Reconnected'), 'reconnect');
    sockets.at(-1).onmessage({data: JSON.stringify({type:'resync'})});
    assert.match(el('#toast-root').textContent, /Some live updates were missed/);

    click('#new-bot-btn');
    el('#bot-slug').value = 'lab';
    el('#bot-display-name').value = 'Lab';
    el('#bot-role').value = 'Test role overrides';
    el('#bot-role-lite').value = remote;
    el('#bot-role-reviewer').value = 'lmstudio/audit-model';
    el('#bot-form').requestSubmit();
    await wait(() => el('#bot-edit-btn') && el('#bot-modal').classList.contains('hidden'), 'new bot');
    click('#bot-edit-btn');
    assert.equal(el('#bot-role-lite').value, remote);
    assert.equal(el('#bot-role-reviewer').value, 'lmstudio/audit-model');
    assert.deepEqual(errors, []);
  } catch (err) {
    if (expectedLogs.size) console.error('Expected fixture events seen:', [...expectedLogs].join(', '));
    throw err;
  } finally {
    closing = true;
    for (const socket of sockets) {
      socket.onclose = socket.onerror = null;
      socket.close();
    }
    if (studio.listening) studio.close();
    server.kill();
    dom?.window.close();
    if (server.pid && server.exitCode === null && !server.signalCode) {
      await new Promise(resolve => server.once('exit', resolve));
    }
    fs.rmSync(home, { recursive: true, force: true });
  }
  console.log('Dashboard integration passed');
}
check().catch(err => { console.error(err); process.exitCode = 1; });
