(() => {
  'use strict';

  const TOKEN_KEY = 'epicradle_web_token';
  const THEME_KEY = 'epicradle_web_theme';
  const FOCUS_KEY = 'epicradle_web_focus_mode';
  const CONSOLE_STORAGE_KEY = 'epicradle_console_logs_v1';
  // Tab keys are internal. The names a person types match the terminal UI where the meaning is the same.
  const inspectorTabs = {
    workspace: 'Overview', inbox: 'Inbox', crew: 'Crewmates & memory',
    missions: 'Missions & schedules', artifacts: 'Artifacts & deployments',
    knowledge: 'Shared knowledge', policy: 'Policy & eval', xray: 'History', mcp: 'MCP & mesh',
  };
  const inspectorCommandNames = {
    workspace: '/overview', inbox: '/inbox', crew: '/crew', missions: '/missions',
    artifacts: '/artifacts', knowledge: '/knowledge', policy: '/policy', xray: '/history', mcp: '/mcp',
  };
  const inspectorCommandDescs = {
    workspace: 'Open the project overview: usage, limits, checkpoints and context',
    inbox: 'Open the inbox of items that need a decision, and the briefing',
    crew: 'Open crewmates and their memory',
    missions: 'Open missions and schedules',
    artifacts: 'Open published reports and deployments',
    knowledge: 'Open knowledge shared across projects',
    policy: 'Open recent policy decisions and the eval results',
    xray: 'Search this project\'s event history, scrub through a chat and fork it',
    mcp: 'Open MCP servers and refresh their status; also mesh peers and channels',
  };
  const inspectorCommands = Object.keys(inspectorTabs).map((key) => ({ cmd: inspectorCommandNames[key], desc: inspectorCommandDescs[key], key }));
  // Hidden aliases: old dashboard names, and the terminal UI's names for the same views.
  const inspectorAliases = {
    '/workspace': 'workspace', '/xray': 'workspace', '/timeline': 'xray', '/mesh': 'mcp', '/inspector': 'workspace',
  };
  function inspectorKeyForCommand(cmd) {
    const found = inspectorCommands.find((c) => c.cmd === cmd);
    return found ? found.key : (inspectorAliases[cmd] || '');
  }
  const SLASH_CMDS = [
    ...inspectorCommands,
    { cmd: '/checkpoint', desc: 'Save a checkpoint (a copy of the workspace files), with an optional label' },
    { cmd: '/meter', desc: 'Show this chat\'s context use, spend and limits' },
    { cmd: '/telemetry', desc: 'Download this chat\'s telemetry as JSON' },
    { cmd: '/reflect', desc: 'Record lessons from this chat' },
    { cmd: '/mermaid', desc: 'Browse worker, task and chat diagrams' },
    { cmd: '/swarm', desc: 'Show this chat\'s workers, or run a manual four-task workflow' },
    { cmd: '/resume', desc: 'Resume a saved chat in this workspace' },
    { cmd: '/model', desc: 'Open the model editor (Orchestrator, Coder, Lite and Reviewer)' },
    { cmd: '/effort', desc: 'How hard the model thinks: /effort none, low, medium, high, xhigh or max' },
    { cmd: '/set', desc: 'Other model settings: /set speed, service_tier, inference_geo, verbosity, web_search, x_search, web_fetch, file_search, code_execution or refusal_fallback' },
    { cmd: '/events', desc: 'Open the activity log of recent events' },
    { cmd: '/xray', desc: 'Show what fills the model\'s context and where each part came from' },
    { cmd: '/copy-tool', desc: 'Copy the latest tool call and output' },
    { cmd: '/prompts', desc: 'Search your prompts and jump to a turn' },
    { cmd: '/copy', desc: 'Copy the latest completed reply' },
    { cmd: '/mesh', desc: 'Show mesh peers and channels' },
    { cmd: '/new', desc: 'Start a new chat in this project; the current chat stays in history' },
    { cmd: '/stop', desc: 'Stop the active generation immediately' },
    { cmd: '/drafts', desc: 'Notes kept above the composer and never sent: start a message with "# ". /drafts <n> edits one, /drafts clear drops them' },
    { cmd: '/compact', desc: 'Fold older history into a summary; the newest messages stay word for word' },
    { cmd: '/export', desc: 'Download this chat as Markdown' },
    { cmd: '/rewind', desc: 'Restore files and branch the chat before a prompt you choose' },
    { cmd: '/checkpoints', desc: 'List this chat\'s checkpoints' },
    { cmd: '/fork-approaches', desc: 'Try several approaches in parallel, each in its own worktree' },
    { cmd: '/attention', desc: 'Open the attention queue (approvals, diffs, failures)' },
    { cmd: '/board', desc: 'Open the task board across projects' },
    { cmd: '/canvases', desc: 'Open canvases' },
    { cmd: '/inspector', desc: 'Open the inspector (overview, inbox, policy, history, MCP and more)' },
    { cmd: '/settings', desc: 'Set the default models, roles and providers' },
    { cmd: '/project', desc: 'Open an existing repo or create a new project in parallel' },
    { cmd: '/plan', desc: 'Policy mode Plan: read-only, no changes' },
    { cmd: '/ask', desc: 'Policy mode Ask: approve each change before it runs' },
    { cmd: '/auto', desc: 'Policy mode Auto: allow changes without asking (trusted projects)' },
    { cmd: '/briefing', desc: 'Generate and show the briefing (secrets are removed)' },
    { cmd: '/eval', desc: 'Run the built-in safety and quality checks' },
    { cmd: '/focus', desc: 'Toggle focus mode (hide sidebars and drawer)' },
    { cmd: '/theme', desc: 'Cycle dark, light and high contrast' },
    { cmd: '/help', desc: 'Show keyboard shortcuts and commands' },
  ];

  const BOT_SLASH_CMDS = [
    ...inspectorCommands,
    { cmd: '/new', desc: 'Start a new front desk chat for this bot' },
    { cmd: '/model', desc: 'Open the model editor (Orchestrator, Coder, Lite and Reviewer)' },
    { cmd: '/stop', desc: 'Stop the active generation immediately' },
    { cmd: '/export', desc: 'Download this front desk chat as Markdown' },
    { cmd: '/board', desc: 'Open the task board across projects' },
    { cmd: '/attention', desc: 'Open the attention queue (approvals, diffs, failures)' },
    { cmd: '/canvases', desc: 'Switch to the bot\'s canvases tab' },
    { cmd: '/schedules', desc: 'Switch to the bot\'s schedules tab' },
    { cmd: '/tasks', desc: 'Switch to the bot\'s tasks and agenda tab' },
    { cmd: '/playbook', desc: 'Toggle the bot\'s standing playbook' },
    { cmd: '/inspector', desc: 'Open the inspector (overview, inbox, policy, history, MCP and more)' },
    { cmd: '/settings', desc: 'Set the default models, roles and providers' },
    { cmd: '/project', desc: 'Open an existing repo or create a new project in parallel' },
    { cmd: '/plan', desc: 'Policy mode Plan: read-only, no changes' },
    { cmd: '/ask', desc: 'Policy mode Ask: approve each change before it runs' },
    { cmd: '/auto', desc: 'Policy mode Auto: allow changes without asking (trusted projects)' },
    { cmd: '/cleanup', desc: 'Archive finished worker chats started by this bot' },
    { cmd: '/wake', desc: 'Ask the bot to look at pending board tasks and its inbox' },
    { cmd: '/focus', desc: 'Toggle focus mode (hide sidebars and drawer)' },
    { cmd: '/theme', desc: 'Cycle dark, light and high contrast' },
    { cmd: '/help', desc: 'Show keyboard shortcuts and commands' },
  ];

  const state = {
    token: '',
    theme: localStorage.getItem(THEME_KEY) || 'dark',
    focusMode: localStorage.getItem(FOCUS_KEY) === 'true',
    view: 'bot',
    drawerOpen: !window.matchMedia('(max-width: 1040px)').matches,
    catalog: [],
    workspace: null,
    drawerTab: 'overview',
    activeProjectId: null,
    projects: [],
    snapshotsByProject: {},
    sessionsByProject: {},
    eventsBySession: {},
    sessionMeters: {},
    rewindPreviews: {},
    checkpointsBySession: {},
    timelinePreviewBySeq: {},
    workspaceFilesCache: {},
    approvalsByProject: {},
    grantsBySession: {},
    allowDraft: { kind: 'folder', value: '', write: false, always: false, error: '' },
    queuedBySession: {},
    queueSeq: 0,
    noteDrafts: {},
    noteDraftsLoaded: false,
    questionDrafts: {},
    answeringQuestions: new Set(),
    checklistOpen: false,
    liveChecklists: {},
    streamingBySession: {},
    selectedCrewmateSlug: '',
    briefingMd: null,
    evalReport: null,
    selectedArtifact: null,
    scrubSeq: 0,
    fileBrowserDir: '.',
    fileListing: null,
    selectedFileContent: null,
    projectModalTab: 'open',
    browseResult: null,
    settingsData: null,
    discoveredProviders: [],
    discoveredModels: [],
    modelsByProvider: {},
    providerErrors: {},
    loadingProviders: {},
    selectedProviderKeyId: null,
    composerProviderId: '',
    composerProviderSessionKey: '',
    sessionModelEditorOpen: false,
    showArchivedSessions: false,
    expandedSubagentsByProject: {},
    bots: [],
    activeBotSlug: 'lead',
    botTargetProjectId: '',
    botSubTab: 'chat',
    botDetailsBySlug: {},
    botModalEditSlug: null,
    botApprovals: [],
    boardData: null,
    boardError: null,
    boardMode: 'kanban',
    boardFilterBot: '',
    boardFilterProject: '',
    boardFilterEpic: '',
    canvases: [],
    botSchedules: [],
    activeCanvasSlug: null,
    activeCanvasDetail: null,
    canvasEditMode: 'preview',
    canvasError: '',
    playbookOpen: false,
    canvasChannelId: '',
    canvasIframe: null,
    canvasRenderedKey: '',
    canvasLoadSeq: 0,
    canvasLastActionAt: 0,
    attentionData: null,
    attentionLoadSeq: 0,
    knowledgeEntries: [],
    mcpCatalogData: null,
    inspectorTab: 'workspace',
    expandedAttentionDiffs: {},
    workerInspectTaskId: null,
    workerInspectData: null,
    pendingImages: [],
    blobUrlCache: {},
    workerInspectPatch: '',
    cmdPaletteOpen: false,
    cmdPaletteIdx: 0,
    slashMatches: [],
    slashIdx: 0,
    mentionMatches: [],
    mentionIdx: 0,
    mentionRange: null,
    editingTurn: null,
    promptHistoryByContext: {},
    historyIdxByContext: {},
    draftsByContext: {},
    chatSearchOpen: false,
    chatSearchQuery: '',
    streamTimerId: null,
    streamRenderRaf: { bot: null, chat: null },
    focusedApprovalCallId: null,
    codeCopyRegistry: {},
    consoleOpen: false,
    consoleFilter: 'all',
    consoleLogs: [],
    consoleUnreadErrors: 0,
    tickerByProject: {},
    ws: null,
    wsReconnectDelay: 1000,
    wsWasDown: false,
  };

  function applyTheme(nextTheme) {
    const t = ['light','contrast'].includes(nextTheme) ? nextTheme : 'dark';
    state.theme = t;
    document.documentElement.dataset.theme = t;
    try { localStorage.setItem(THEME_KEY, t); } catch (_) {}
    const btn = document.getElementById('toggle-theme-btn');
    if (btn) {
      btn.textContent = {dark:'☀', light:'◐', contrast:'☾'}[t];
      btn.title = 'Switch to ' + {dark:'light', light:'high contrast', contrast:'dark'}[t] + ' theme (/theme)';
      btn.setAttribute('aria-label', btn.title);
    }
  }
  function cycleTheme() {
    applyTheme({ dark: 'light', light: 'contrast', contrast: 'dark' }[state.theme]);
  }
  applyTheme(state.theme);

  function applyFocusMode(on) {
    state.focusMode = Boolean(on);
    document.body.classList.toggle('focus-mode', state.focusMode);
    try { localStorage.setItem(FOCUS_KEY, state.focusMode ? 'true' : 'false'); } catch (_) {}
    const btn = document.getElementById('toggle-focus-btn');
    if (btn) {
      btn.textContent = state.focusMode ? '⛶ Exit Focus' : '⛶ Focus';
      btn.title = state.focusMode ? 'Exit Focus Mode (Cmd+. / Ctrl+.)' : 'Toggle focus mode (Cmd+. / Ctrl+.)';
    }
  }
  applyFocusMode(state.focusMode);

  function esc(str) {
    return String(str ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  let consoleSeq = 0;
  let consolePersistTimer = null;

  function scheduleConsolePersist() {
    if (consolePersistTimer) return;
    consolePersistTimer = setTimeout(() => {
      consolePersistTimer = null;
      try {
        const compact = (state.consoleLogs || []).slice(-150).map((e) => ({
          ts: e.ts,
          level: e.level,
          source: e.source,
          message: String(e.message || '').slice(0, 600),
          detail: e.detail ? String(e.detail).slice(0, 1500) : null,
        }));
        sessionStorage.setItem(CONSOLE_STORAGE_KEY, JSON.stringify(compact));
      } catch (_) {}
    }, 400);
  }

  function hydratePersistedConsoleLogs() {
    try {
      const raw = sessionStorage.getItem(CONSOLE_STORAGE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (!Array.isArray(parsed) || parsed.length === 0) return;
      state.consoleLogs = parsed.map((e) => ({
        id: ++consoleSeq,
        ts: String(e.ts || ''),
        level: String(e.level || 'info'),
        source: String(e.source || 'runtime'),
        message: String(e.message || ''),
        detail: e.detail ? String(e.detail) : null,
      }));
      const now = new Date();
      const pad = (n, w = 2) => String(n).padStart(w, '0');
      const ts = `${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}.${pad(now.getMilliseconds(), 3)}`;
      state.consoleLogs.push({
        id: ++consoleSeq,
        ts,
        level: 'info',
        source: 'console',
        message: `Restored ${parsed.length} console entry(s) from previous page session`,
        detail: null,
      });
    } catch (_) {}
  }

  function scheduleStreamRender(mode) {
    if (typeof window.requestAnimationFrame !== 'function') {
      if (mode === 'bot') renderBotMessages();
      else renderChatMessages();
      syncComposerRunningState();
      return;
    }
    if (state.streamRenderRaf[mode]) return;
    state.streamRenderRaf[mode] = window.requestAnimationFrame(() => {
      state.streamRenderRaf[mode] = null;
      if (mode === 'bot') {
        if (state.view === 'bot') renderBotMessages();
      } else if (state.view === 'chat') {
        renderChatMessages();
      }
      syncComposerRunningState();
    });
  }

  function formatConsoleEntryText(entry) {
    return `[${entry.ts}] [${entry.level.toUpperCase()}] [${entry.source}] ${entry.message}${entry.detail ? '\n' + entry.detail : ''}`;
  }

  function updateConsoleChrome() {
    const panel = document.getElementById('dev-console');
    const toggleBtn = document.getElementById('toggle-console-btn');
    const errBadge = document.getElementById('console-err-count');
    if (panel) panel.classList.toggle('hidden', !state.consoleOpen);
    if (toggleBtn) toggleBtn.classList.toggle('active-toggle', state.consoleOpen);
    if (errBadge) {
      errBadge.classList.toggle('hidden', state.consoleUnreadErrors === 0);
      errBadge.textContent = String(state.consoleUnreadErrors);
    }
    document.querySelectorAll('#console-filter-group .pill').forEach((p) => {
      p.classList.toggle('active', p.dataset.cfilter === state.consoleFilter);
    });
  }

  function getFilteredConsoleLogs() {
    return (state.consoleLogs || []).filter((entry) => {
      if (state.consoleFilter === 'all') return true;
      if (state.consoleFilter === 'error') return entry.level === 'error' || entry.level === 'warn';
      return entry.source === state.consoleFilter;
    });
  }

  function renderDevConsole() {
    updateConsoleChrome();
    const totalEl = document.getElementById('console-total-count');
    const body = document.getElementById('dev-console-body');
    if (!body || !state.consoleOpen) return;
    const items = getFilteredConsoleLogs();
    if (totalEl) totalEl.textContent = `${items.length} / ${state.consoleLogs.length} entries`;

    if (items.length === 0) {
      body.innerHTML = '<div class="muted" style="padding:8px 4px;">No matching console entries yet. Runtime errors, failed API requests, and WebSocket events appear here.</div>';
      return;
    }

    body.innerHTML = items.map((entry) => {
      const fullText = entry.detail ? `${entry.message}\n${entry.detail}` : entry.message;
      return `<div class="console-row console-row-${esc(entry.level)}">
        <span class="console-ts">${esc(entry.ts)}</span>
        <span class="console-lvl console-lvl-${esc(entry.level)}">${esc(entry.level)}</span>
        <span class="console-src">[${esc(entry.source)}]</span>
        <div class="console-msg">${esc(fullText)}</div>
        <button type="button" class="btn btn-xs btn-ghost console-copy-row" data-copy-log="${esc(entry.id)}" title="Copy entry">Copy</button>
      </div>`;
    }).join('');
    body.scrollTop = body.scrollHeight;
  }

  function setConsoleOpen(open, filter = null) {
    state.consoleOpen = open;
    if (filter) state.consoleFilter = filter;
    if (open) state.consoleUnreadErrors = 0;
    renderDevConsole();
  }

  function logConsole(level, source, message, detail = null) {
    const now = new Date();
    const pad = (n, w = 2) => String(n).padStart(w, '0');
    const ts = `${pad(now.getHours())}:${pad(now.getMinutes())}:${pad(now.getSeconds())}.${pad(now.getMilliseconds(), 3)}`;
    const entry = {
      id: ++consoleSeq,
      ts,
      level,
      source,
      message: String(message ?? ''),
      detail: detail ? String(detail) : null,
    };
    state.consoleLogs.push(entry);
    if (state.consoleLogs.length > 500) {
      state.consoleLogs.splice(0, state.consoleLogs.length - 500);
    }
    if (level === 'error' && !state.consoleOpen) {
      state.consoleUnreadErrors += 1;
    }
    if (level === 'error') {
      console.error(`[epicradle:${source}]`, entry.message, entry.detail || '');
    } else if (level === 'warn') {
      console.warn(`[epicradle:${source}]`, entry.message, entry.detail || '');
    }
    scheduleConsolePersist();
    renderDevConsole();
  }

  function showToast(msg, isError = false, projectId) {
    if (projectId && projectId !== state.activeProjectId) return;
    const root = document.getElementById('toast-root');
    const el = document.createElement('div');
    const looksErr = isError || /\berror\b|\bfailed\b|\brejected\b/i.test(String(msg || ''));
    el.className = looksErr ? 'toast toast-error' : 'toast';
    if (projectId) el.dataset.toastProject = projectId;
    // Keep progress and actionable notices intact. A burst of routine
    // updates must leave the composer and approval controls reachable.
    const selector = looksErr ? '.toast-error:not(.toast-action)' : '.toast:not(.toast-error, .toast-progress, .toast-action)';
    const prior = [...root.querySelectorAll(selector)];
    for (const old of prior.slice(0, Math.max(0, prior.length - (looksErr ? 1 : 0)))) old.remove();
    const textDiv = document.createElement('div');
    textDiv.textContent = msg;
    el.appendChild(textDiv);
    if (looksErr) {
      const hint = document.createElement('div');
      hint.className = 'toast-hint';
      hint.textContent = 'Click to open Dev Console & copy full error';
      el.appendChild(hint);
      el.tabIndex = 0;
      el.setAttribute('role', 'button');
      el.addEventListener('keydown', e => {
        if (e.key === 'Escape') el.remove();
        if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); el.click(); }
      });
      el.addEventListener('click', () => {
        setConsoleOpen(true, 'error');
        el.remove();
      });
    }
    root.appendChild(el);
    setTimeout(() => el.remove(), looksErr ? 7500 : 3500);
  }

  // Long work: show that it is running, then say when it ended. The note stays until the work ends.
  async function withProgress(label, work, { done = null } = {}) {
    const root = document.getElementById('toast-root');
    const el = document.createElement('div');
    el.className = 'toast toast-progress';
    el.setAttribute('role', 'status');
    el.textContent = `${label}…`;
    root.appendChild(el);
    try {
      const result = await work();
      el.remove();
      if (done) showToast(typeof done === 'function' ? done(result) : done);
      return result;
    } catch (err) {
      el.remove();
      throw err;
    }
  }

  function showActionToast(msg, actionLabel, onAction) {
    const root = document.getElementById('toast-root');
    const el = document.createElement('div');
    el.className = 'toast toast-action';
    const textDiv = document.createElement('div');
    textDiv.textContent = msg;
    el.appendChild(textDiv);
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'btn btn-xs btn-primary';
    btn.style.marginTop = '6px';
    btn.textContent = actionLabel;
    btn.addEventListener('click', async (ev) => {
      ev.stopPropagation();
      el.remove();
      await onAction();
    });
    el.appendChild(btn);
    root.appendChild(el);
    setTimeout(() => el.remove(), 12000);
  }

  // Turn endings and failures: say what happened and what to do next, with a button for the next step.
  const OUTCOME_ACTIONS = {
    model: 'Choose a model',
    key: 'Open provider settings',
    limits: 'Edit limits',
    steplimit: 'Raise the step limit',
    continue: 'Continue',
    compact: 'Compact history',
    newchat: 'New chat',
    policy: 'Open policy',
    retry: 'Try again',
  };

  function normalizeFinishReason(reason) {
    return String(reason || '').replace(/([a-z])([A-Z])/g, '$1_$2').toLowerCase();
  }

  // Plain words for a finish reason. Never show the raw enum name.
  function finishReasonLabel(reason) {
    const labels = {
      stop: 'Finished', tool_use: 'Waiting for tool results', max_tokens: 'Reply cut off at the output limit',
      budget_exceeded: 'Stopped at the spending limit', cancelled: 'Stopped', failed: 'Failed',
      step_limit: 'Stopped at the step limit', error: 'Failed',
    };
    const key = normalizeFinishReason(reason);
    return labels[key] || (key ? key.replace(/_/g, ' ') : 'In progress…');
  }

  // What a finished turn tells the person to do, if it ended before the work was done.
  function turnOutcomeNotice(reason) {
    switch (normalizeFinishReason(reason)) {
      case 'step_limit':
        return { text: 'This turn stopped at its step limit before the work was done. Continue to let it pick up where it stopped, or raise the step limit.', actions: ['continue', 'steplimit'] };
      case 'max_tokens':
        return { text: 'The reply was cut off at the output limit. Continue to get the rest, or raise the output limit.', actions: ['continue', 'limits'] };
      case 'budget_exceeded':
        return { text: 'This chat reached its spending limit, so the turn stopped. Raise or clear the limit to go on.', actions: ['limits'] };
      default:
        return null;
    }
  }

  // Turn a runtime or provider error into a message with a next step.
  function explainProblem(raw) {
    const message = String(raw || '').trim() || 'Something went wrong.';
    const lower = message.toLowerCase();
    // The runtime words a provider failure itself: what happened, what to try, then what the
    // provider said. Show that text as it is and only choose the buttons.
    const worded = [
      [/^epicradle could not reach the model server/, ['retry', 'key']],
      [/^the provider .*did not accept the credentials/, ['key', 'model']],
      [/^the provider .*(limiting how often|had a problem on its side)/, ['retry', 'model']],
      [/^(the provider |the account at the provider |the safety filter of the provider |the local model server |the model is not loaded |the model `)/, ['model']],
      [/^the model call could not be made/, ['key', 'model']],
    ].find(([pattern]) => pattern.test(lower));
    if (worded) return { text: message, actions: worded[1] };
    if (/no model selected|missing model id/.test(lower)) {
      return { text: 'No model is chosen yet, so nothing was sent. Choose a provider and a model, then send your prompt again.', actions: ['model'] };
    }
    if (/larger than the model's context window|context window|context length|too many tokens/.test(lower)) {
      return { text: 'This chat no longer fits in the model\'s context window. Compact the history to make room, start a new chat, or choose a model with a larger window.', actions: ['compact', 'newchat', 'model'] };
    }
    if (/budget|spending limit|spend limit/.test(lower) && /exceed|reached|limit/.test(lower)) {
      return { text: 'This chat reached its spending limit. Raise or clear the limit to go on.', actions: ['limits'] };
    }
    if (/\b(401|403)\b|unauthori[sz]ed|forbidden|invalid.{0,12}(api )?key|api key|credential|not configured|authentication/.test(lower)) {
      return { text: `The provider did not accept the request. Check the API key for this provider, then send your prompt again. Details: ${message}`, actions: ['key', 'model'] };
    }
    if (/transport|connection|connect|network|timed out|timeout|unreachable|dns|refused|error sending request|failed to fetch/.test(lower)) {
      return { text: `epiCradle could not reach the model server. Check that it is running and that the address in the settings is right, then try again. Details: ${message}`, actions: ['retry', 'key'] };
    }
    return { text: message, actions: [] };
  }

  function outcomeButtonsHtml(actions, { last = true } = {}) {
    return (actions || [])
      .filter((a) => last || a !== 'continue')
      .map((a) => `<button type="button" class="btn btn-xs${a === 'continue' ? ' btn-primary' : ''}" data-outcome-action="${esc(a)}">${esc(OUTCOME_ACTIONS[a] || a)}</button>`)
      .join(' ');
  }

  async function runOutcomeAction(action) {
    try {
      if (action === 'model') return await openModelEditor();
      if (action === 'key') return await openSettingsModal();
      if (action === 'limits') {
        const sid = activeSessionId();
        if (sid) {
          try { state.sessionMeters[sessionKey(state.activeProjectId, sid)] = await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/meter`, state.activeProjectId), {}, false); } catch (_) {}
        }
        return editRecord('budget');
      }
      if (action === 'steplimit') {
        const sid = activeSessionId();
        if (sid) {
          try { state.sessionMeters[sessionKey(state.activeProjectId, sid)] = await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/meter`, state.activeProjectId), {}, false); } catch (_) {}
        }
        return await editRecord('budget', { focus: 'max_steps' });
      }
      if (action === 'continue') return await handleSlashOrPrompt('Continue from where you stopped.');
      if (action === 'compact') return await handleSlashOrPrompt('/compact');
      if (action === 'newchat') return await handleSlashOrPrompt('/new');
      if (action === 'policy') return openInspector('policy');
      if (action === 'retry') {
        const input = document.getElementById('chat-input');
        if (input && input.value.trim()) document.getElementById('chat-form')?.requestSubmit();
        else showToast('Type your prompt again to retry.');
      }
    } catch (err) { showToast(err.message, true); }
  }

  // A toast for a failure, with one button per next step.
  function showProblemToast(raw) {
    const problem = explainProblem(raw);
    const root = document.getElementById('toast-root');
    const el = document.createElement('div');
    el.className = 'toast toast-error toast-action';
    const textDiv = document.createElement('div');
    textDiv.textContent = problem.text;
    el.appendChild(textDiv);
    if (problem.actions.length) {
      const row = document.createElement('div');
      row.className = 'row-gap';
      row.style.marginTop = '6px';
      row.innerHTML = outcomeButtonsHtml(problem.actions, { last: false });
      row.addEventListener('click', (ev) => {
        const btn = ev.target.closest('[data-outcome-action]');
        if (!btn) return;
        ev.stopPropagation();
        el.remove();
        runOutcomeAction(btn.dataset.outcomeAction);
      });
      el.appendChild(row);
    }
    const hint = document.createElement('div');
    hint.className = 'toast-hint';
    hint.textContent = 'Click the text to see the full error in the Dev Console';
    el.appendChild(hint);
    textDiv.addEventListener('click', () => { setConsoleOpen(true, 'error'); el.remove(); });
    root.appendChild(el);
    setTimeout(() => el.remove(), 15000);
  }

  let activeDialogResolve = null;
  function settleActiveDialog(val) {
    const modal = document.getElementById('app-dialog-modal');
    if (modal) modal.classList.add('hidden');
    const resolve = activeDialogResolve;
    activeDialogResolve = null;
    if (resolve) resolve(val);
  }

  function openConfirmDialog({ title = 'Confirm Action', message = '', confirmLabel = 'Confirm', danger = false } = {}) {
    if (activeDialogResolve) settleActiveDialog(false);
    return new Promise((resolve) => {
      const modal = document.getElementById('app-dialog-modal');
      const titleEl = document.getElementById('app-dialog-title');
      const msgEl = document.getElementById('app-dialog-message');
      const wrapEl = document.getElementById('app-dialog-input-wrap');
      const confirmBtn = document.getElementById('app-dialog-confirm');
      const cancelBtn = document.getElementById('app-dialog-cancel');
      if (!modal || !titleEl || !msgEl || !wrapEl || !confirmBtn || !cancelBtn) {
        resolve(false);
        return;
      }
      titleEl.textContent = title;
      msgEl.textContent = message;
      wrapEl.classList.add('hidden');
      confirmBtn.textContent = confirmLabel;
      confirmBtn.className = danger ? 'btn btn-danger' : 'btn btn-primary';
      activeDialogResolve = () => resolve(false);
      confirmBtn.onclick = () => {
        activeDialogResolve = null;
        modal.classList.add('hidden');
        resolve(true);
      };
      cancelBtn.onclick = () => settleActiveDialog(false);
      modal.classList.remove('hidden');
      setTimeout(() => confirmBtn.focus(), 10);
    });
  }

  function openPromptDialog({ title = 'Input Required', message = '', defaultValue = '', placeholder = '', confirmLabel = 'Save' } = {}) {
    if (activeDialogResolve) settleActiveDialog(null);
    return new Promise((resolve) => {
      const modal = document.getElementById('app-dialog-modal');
      const titleEl = document.getElementById('app-dialog-title');
      const msgEl = document.getElementById('app-dialog-message');
      const wrapEl = document.getElementById('app-dialog-input-wrap');
      const inputEl = document.getElementById('app-dialog-input');
      const confirmBtn = document.getElementById('app-dialog-confirm');
      const cancelBtn = document.getElementById('app-dialog-cancel');
      if (!modal || !titleEl || !msgEl || !wrapEl || !inputEl || !confirmBtn || !cancelBtn) {
        resolve(null);
        return;
      }
      titleEl.textContent = title;
      msgEl.textContent = message;
      wrapEl.classList.remove('hidden');
      inputEl.value = defaultValue || '';
      inputEl.placeholder = placeholder || '';
      confirmBtn.textContent = confirmLabel;
      confirmBtn.className = 'btn btn-primary';
      activeDialogResolve = () => resolve(null);
      const submitVal = () => {
        const val = inputEl.value;
        activeDialogResolve = null;
        modal.classList.add('hidden');
        resolve(val);
      };
      confirmBtn.onclick = submitVal;
      cancelBtn.onclick = () => settleActiveDialog(null);
      inputEl.onkeydown = (ev) => {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          submitVal();
        } else if (ev.key === 'Escape') {
          ev.preventDefault();
          ev.stopPropagation();
          settleActiveDialog(null);
        }
      };
      modal.classList.remove('hidden');
      setTimeout(() => {
        inputEl.focus();
        inputEl.select();
      }, 10);
    });
  }

  window.addEventListener('error', (ev) => {
    logConsole('error', 'browser', ev.message || 'Uncaught script error', ev.filename ? `${ev.filename}:${ev.lineno}:${ev.colno}` : null);
  });
  window.addEventListener('unhandledrejection', (ev) => {
    const reason = ev.reason && ev.reason.message ? ev.reason.message : String(ev.reason || 'Unhandled promise rejection');
    logConsole('error', 'browser', reason);
  });

  function loadInitialToken() {
    const hash = window.location.hash || '';
    const match = hash.match(/token=([^&]+)/);
    if (match && match[1]) {
      const tok = new URLSearchParams(hash.slice(1)).get('token');
      history.replaceState(null, '', window.location.pathname + window.location.search);
      return tok || '';
    }
    return sessionStorage.getItem(TOKEN_KEY) || '';
  }

  function withProject(path, projectId = state.activeProjectId) {
    if (!projectId) return path;
    const sep = path.includes('?') ? '&' : '?';
    return `${path}${sep}project=${encodeURIComponent(projectId)}`;
  }

  async function apiFetch(path, options = {}, scopedProject = true) {
    const token = state.token;
    const url = scopedProject ? withProject(path) : path;
    const method = (options.method || 'GET').toUpperCase();
    const headers = Object.assign({}, options.headers || {}, {
      Authorization: 'Bearer ' + state.token,
    });
    if (method !== 'GET' && method !== 'HEAD') {
      headers['X-epiCradle-CSRF'] = '1';
      if (options.body && !headers['Content-Type']) {
        headers['Content-Type'] = 'application/json';
      }
    }
    const started = performance.now();
    let resp;
    try {
      resp = await fetch(url, Object.assign({}, options, { method, headers }));
    } catch (netErr) {
      logConsole('error', 'api', `${method} ${url} network error: ${netErr.message || netErr}`);
      throw new Error('Cannot reach epiCradle. Check that it is still running (start it again with `epicradle web`), then try again.');
    }
    const elapsedMs = Math.round(performance.now() - started);
    if (resp.status === 401) {
      logConsole('error', 'api', `${method} ${url} -> 401 Unauthorized (${elapsedMs}ms)`);
      if (state.token === token) {
        state.token = '';
        sessionStorage.removeItem(TOKEN_KEY);
        const previous = state.ws;
        state.ws = null;
        previous?.close();
        openAuthGate('The access token was rejected or has expired. Open the address that `epicradle web` printed, including the part after #.');
      }
      throw new Error('Unauthorized');
    }
    const text = await resp.text();
    let parsed = null;
    try { parsed = text ? JSON.parse(text) : null; } catch (_) { parsed = text; }
    if (!resp.ok) {
      const errMsg = (parsed && parsed.error) ? parsed.error : ('HTTP ' + resp.status);
      logConsole('error', 'api', `${method} ${url} -> HTTP ${resp.status} (${elapsedMs}ms): ${errMsg}`);
      const failure = new Error(errMsg);
      failure.status = resp.status;
      throw failure;
    }
    if (method !== 'GET' && method !== 'HEAD') {
      logConsole('info', 'api', `${method} ${url} -> ${resp.status} (${elapsedMs}ms)`);
    }
    return parsed;
  }

  const ALLOWED_IMAGE_TYPES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif']);
  async function uploadImageFile(file) {
    if (!file) return;
    const mime = String(file.type || '').toLowerCase();
    if (!ALLOWED_IMAGE_TYPES.has(mime)) {
      showToast('Only PNG, JPEG, WEBP, or GIF images are supported.', true);
      return;
    }
    if (file.size > 1572864) {
      showToast('Image exceeds 1.5 MiB upload limit.', true);
      return;
    }
    const pid = state.activeProjectId;
    const sid = activeSessionId();
    const dataUrl = await new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || ''));
      reader.onerror = () => reject(new Error('Failed to read image file'));
      reader.readAsDataURL(file);
    });
    if (pid !== state.activeProjectId || sid !== activeSessionId()) return;
    const uploaded = await apiFetch('/api/uploads/image', {
      method: 'POST',
      body: JSON.stringify({
        mime_type: mime,
        data_base64: dataUrl,
        alt: file.name || 'image',
      }),
    });
    if (pid !== state.activeProjectId || sid !== activeSessionId()) return;
    if (uploaded && uploaded.blob_hash) {
      state.blobUrlCache[uploaded.blob_hash] = URL.createObjectURL(file);
      state.pendingImages.push({
        blob_hash: uploaded.blob_hash,
        mime_type: uploaded.mime_type,
        alt: uploaded.alt || file.name || '',
      });
      if (state.view === 'chat') {
        renderView();
      }
    }
  }

  async function hydrateImageBlobs(rootEl) {
    if (!rootEl) return;
    const imgs = rootEl.querySelectorAll('img[data-blob-hash]');
    for (const img of imgs) {
      const hash = img.dataset.blobHash;
      if (!hash) continue;
      if (state.blobUrlCache[hash]) {
        if (img.getAttribute('src') !== state.blobUrlCache[hash]) {
          img.src = state.blobUrlCache[hash];
        }
        continue;
      }
      if (img.dataset.fetchingBlob === '1') continue;
      img.dataset.fetchingBlob = '1';
      try {
        const resp = await fetch(withProject(`/api/blobs/${encodeURIComponent(hash)}`), {
          headers: { Authorization: 'Bearer ' + state.token },
        });
        if (resp.ok) {
          const blob = await resp.blob();
          const url = URL.createObjectURL(blob);
          state.blobUrlCache[hash] = url;
          img.src = url;
        }
      } catch (_) {}
    }
  }

  function activeSnapshot() {
    return state.snapshotsByProject[state.activeProjectId] || null;
  }

  function activeSessionId() {
    return state.sessionsByProject[state.activeProjectId] || null;
  }

  function activeApprovals() {
    return state.approvalsByProject[state.activeProjectId] || [];
  }

  function openAuthGate(errorMsg) {
    const gate = document.getElementById('auth-gate');
    const err = document.getElementById('auth-error');
    gate.classList.remove('hidden');
    document.getElementById('auth-token-input').focus();
    if (errorMsg) {
      err.textContent = errorMsg;
      err.classList.remove('hidden');
    } else {
      err.classList.add('hidden');
    }
  }

  function closeAuthGate() {
    document.getElementById('auth-gate').classList.add('hidden');
  }

  function setWsBadge(kind, label) {
    const el = document.getElementById('ws-status');
    el.innerHTML = `<span class="led led-${esc(kind)}"></span> ${esc(label)}`;
  }

  function sessionKey(pid, sid) {
    return `${pid}:${sid}`;
  }

  function ensureStreamSlot(pid, sid) {
    const k = sessionKey(pid, sid);
    if (!state.streamingBySession[k]) {
      state.streamingBySession[k] = {
        running: false,
        stopping: false,
        startedAt: null,
        activeTool: '',
        prompt: '',
        thinking: '',
        text: '',
        tools: [],
      };
    }
    return state.streamingBySession[k];
  }

  function activeStreamInfo() {
    if (state.view === 'bot' && state.activeBotSlug) {
      const slug = state.activeBotSlug;
      const summary = (state.bots || []).find((b) => b.slug === slug);
      const detail = state.botDetailsBySlug[slug];
      const bot = (detail && detail.bot) || summary;
      const sid = bot && bot.front_desk_session_id;
      const slot = sid ? state.streamingBySession[sessionKey('__bots__', sid)] : null;
      const running = Boolean((slot && slot.running) || (detail && detail.running));
      return {
        mode: 'bot',
        slug,
        sid,
        slot,
        running,
        stopping: Boolean(slot && slot.stopping),
        stopBtnId: 'bot-stop-btn',
        sendBtnId: 'bot-send-btn',
      };
    }
    if (state.view === 'chat') {
      const pid = state.activeProjectId;
      const sid = activeSessionId();
      const slot = pid && sid ? state.streamingBySession[sessionKey(pid, sid)] : null;
      const s = activeSnapshot();
      const boardItem = sid && s && Array.isArray(s.session_board)
        ? s.session_board.find((i) => i.session.id === sid)
        : null;
      // The board rolls background workers up to the parent. Only a direct
      // turn should disable its composer.
      const running = Boolean(slot?.running || s?.running_sessions?.includes(sid) ||
        (boardItem?.state === 'working' && boardItem.is_subagent && !boardItem.active_children));
      return {
        mode: 'chat',
        pid,
        sid,
        slot,
        running,
        stopping: Boolean(slot && slot.stopping),
        stopBtnId: 'chat-stop-btn',
        sendBtnId: 'chat-send-btn',
      };
    }
    return null;
  }

  function syncComposerRunningState() {
    const info = activeStreamInfo();
    if (!info) {
      if (state.streamTimerId) {
        clearInterval(state.streamTimerId);
        state.streamTimerId = null;
      }
      return;
    }
    const stopBtn = document.getElementById(info.stopBtnId);
    const sendBtn = document.getElementById(info.sendBtnId);
    if (stopBtn) {
      stopBtn.classList.toggle('hidden', !info.running);
      stopBtn.disabled = info.stopping;
      stopBtn.textContent = info.stopping ? 'Stopping…' : '■ Stop';
    }
    if (sendBtn) {
      // A chat takes messages while it works: they are queued behind the current tool call.
      const queues = info.mode === 'chat';
      sendBtn.classList.toggle('hidden', info.running && !queues);
      sendBtn.textContent = info.running && queues ? 'Queue ↑' : 'Send ↑';
      if (info.running && queues) sendBtn.title = 'The model reads it after its current tool call';
      else sendBtn.removeAttribute('title');
    }

    const bar = document.getElementById('stream-status-bar');
    const barTxt = document.getElementById('stream-status-text');
    if (bar && barTxt) {
      bar.classList.toggle('hidden', !info.running);
      if (info.running) {
        const elapsed = info.slot && info.slot.startedAt
          ? Math.max(0, Math.floor((Date.now() - info.slot.startedAt) / 1000))
          : 0;
        const toolPart = info.slot && info.slot.activeTool ? ` · running ${info.slot.activeTool}` : '';
        barTxt.textContent = info.stopping
          ? `Stopping generation… (${elapsed}s)`
          : `Generating${toolPart} · ${elapsed}s`;
      }
    }

    const pill = document.getElementById('active-turn-pill');
    if (pill) {
      if (info.running) {
        const elapsed = info.slot && info.slot.startedAt
          ? Math.max(0, Math.floor((Date.now() - info.slot.startedAt) / 1000))
          : 0;
        pill.className = 'state-pill state-working';
        pill.textContent = info.stopping ? '● Stopping…' : `● Working · ${elapsed}s`;
      } else if (info.mode === 'bot') {
        pill.className = 'state-pill state-ready';
        pill.textContent = 'Ready';
      }
    }

    if (info.running && !state.streamTimerId) {
      state.streamTimerId = setInterval(() => {
        const cur = activeStreamInfo();
        if (!cur || !cur.running) {
          clearInterval(state.streamTimerId);
          state.streamTimerId = null;
          return;
        }
        syncComposerRunningState();
      }, 250);
    } else if (!info.running && state.streamTimerId) {
      clearInterval(state.streamTimerId);
      state.streamTimerId = null;
    }
  }

  async function stopActiveGeneration() {
    const info = activeStreamInfo();
    if (!info || !info.running) return false;
    if (info.slot) {
      info.slot.stopping = true;
    }
    syncComposerRunningState();
    try {
      if (info.mode === 'bot' && info.slug) {
        await apiFetch(`/api/bots/${encodeURIComponent(info.slug)}/cancel`, { method: 'POST', body: '{}' }, false);
        showToast(`Stopped @${info.slug}`);
        await loadBotDetail(info.slug);
      } else if (info.mode === 'chat' && info.sid) {
        await apiFetch(`/api/sessions/${encodeURIComponent(info.sid)}/cancel`, { method: 'POST', body: '{}' });
        showToast('Stopped generation');
        await loadSessionEvents(info.sid, info.pid);
        renderView();
      }
    } catch (err) {
      if (info.slot) info.slot.stopping = false;
      syncComposerRunningState();
      showToast(err.message, true);
    }
    return true;
  }

  async function copyToClipboard(text, btnEl = null) {
    try {
      await navigator.clipboard.writeText(String(text ?? ''));
      if (btnEl) {
        const prev = btnEl.textContent;
        btnEl.textContent = '✓ Copied';
        setTimeout(() => { btnEl.textContent = prev; }, 1400);
      } else {
        showToast('Copied to clipboard');
      }
    } catch (err) {
      showToast('Clipboard copy failed: ' + (err.message || err), true);
    }
  }

  function openHelpModal() {
    const commands = state.view === 'bot' ? BOT_SLASH_CMDS : SLASH_CMDS;
    document.getElementById('help-commands').innerHTML = commands.map(c =>
      `<div class="help-kv"><code>${esc(c.cmd)}</code><span>${esc(c.desc)}</span></div>`).join('');
    const m = document.getElementById('help-modal');
    if (m) m.classList.remove('hidden');
  }
  function closeHelpModal() {
    const m = document.getElementById('help-modal');
    if (m) m.classList.add('hidden');
  }

  function refreshLiveData() {
    refreshSnapshot();
    refreshAttention();
    refreshBoard();
    refreshBots();
    refreshCanvases();
    refreshBotSchedules();
    refreshKnowledge();
    if (state.view === 'bot' && state.activeBotSlug) loadBotDetail(state.activeBotSlug);
  }

  // What an approval grant really covers (see the approval gate in the kernel): it lives in memory,
  // so it ends when the project is closed or epiCradle restarts. Prefix and tool grants are both kept
  // per chat (and cover the workers that chat owns).
  const PREFIX_GRANT_TITLE = (prefix) => esc(`Allows commands that start with ${prefix} in this chat only, until the project is closed or epiCradle restarts. The arguments can differ.`);
  const SESSION_GRANT_TITLE = 'Allows every call of this tool in this chat, until the project is closed or epiCradle restarts.';

  // The answers that allow an approval, for every approval card. A request for a folder outside
  // the workspace is answered by how long the folder stays allowed. A command is answered by how
  // far its prefix reaches.
  function approvalAllowButtons(a, projectId, size) {
    const proj = projectId ? ` data-approve-project="${esc(projectId)}"` : '';
    const btn = (decision, klass, label, title) => {
      const cls = ['btn', size === 'xs' ? 'btn-xs' : '', klass].filter(Boolean).join(' ');
      return `<button type="button" class="${cls}" data-approve-call="${esc(a.call_id)}" data-decision="${decision}"${proj}${title ? ` title="${title}"` : ''}>${label}</button>`;
    };
    if (a.access) {
      const where = esc(a.access.folder);
      return [
        btn('allow_once', 'btn-ok', 'Allow this turn', `Allows ${where} for this turn only.`),
        btn('allow_session', '', 'Allow this chat', `Allows ${where} in this chat, until the project is closed or epiCradle restarts.`),
        btn('allow_always', 'btn-primary', 'Always allow', `Allows ${where} in every chat on this workspace, and remembers it.`),
      ].join('\n');
    }
    const parts = [btn('allow_once', 'btn-ok', 'Allow once')];
    // A project task is remembered as this exact definition, never as the whole tool.
    const task = a.tool_name === 'task_run';
    if (a.suggested_prefix && task) {
      parts.push(btn('allow_prefix', 'btn-primary', 'Allow this task and arguments in this chat', 'For this definition, command and folder in this chat. A change asks again.'));
      parts.push(btn('allow_always', '', 'Always allow this task and arguments here', 'For this definition, command and folder in every chat on this workspace. A change asks again.'));
    } else if (a.suggested_prefix) {
      parts.push(btn('allow_prefix', 'btn-primary', `Allow <code>${esc(a.suggested_prefix)} …</code> in this chat`, PREFIX_GRANT_TITLE(a.suggested_prefix)));
      parts.push(btn('allow_always', '', `Always allow <code>${esc(a.suggested_prefix)} …</code>`, esc(`Allows commands that start with ${a.suggested_prefix} in every chat on this workspace, and remembers it.`)));
    }
    if (!task && !a.tool_name?.endsWith(' (sibling)') && !['request_effort', 'web_search', 'web_fetch'].includes(a.tool_name)) {
      parts.push(btn('allow_session', a.suggested_prefix ? '' : 'btn-primary', `Allow all ${esc(a.tool_name)} calls in this chat`, SESSION_GRANT_TITLE));
    }
    return parts.join('\n');
  }

  let reconnectTimer;
  function connectWebSocket() {
    clearTimeout(reconnectTimer);
    if (!state.token) return;
    if (state.ws) {
      try { state.ws.close(); } catch (_) {}
    }
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${proto}//${window.location.host}/ws/events`;
    setWsBadge('warn', state.wsWasDown ? 'Reconnecting…' : 'Connecting…');
    const ws = new WebSocket(wsUrl, ['epicradle.v1', 'bearer-url.' + encodeURIComponent(state.token)
      .replace(/[()]/g, c => c === '(' ? '%28' : '%29')]);
    state.ws = ws;

    ws.onopen = () => {
      if (state.ws !== ws) return;
      if (state.wsReconnectDelay > 1000) refreshLiveData();
      state.wsReconnectDelay = 1000;
      setWsBadge('ok', 'Live');
      if (state.wsWasDown) {
        state.wsWasDown = false;
        showToast('Reconnected. Chats, approvals and running turns were refreshed.');
      }
      logConsole('info', 'ws', `Connected to ${wsUrl}`);
    };

    ws.onerror = () => {
      if (state.ws !== ws) return;
      logConsole('warn', 'ws', `WebSocket error on ${wsUrl}`);
    };

    ws.onmessage = (evt) => {
      if (state.ws !== ws) return;
      let data = null;
      try { data = JSON.parse(evt.data); } catch (_) { return; }

      if (data.type === 'refresh_hint') {
        refreshLiveData();
        return;
      }
      if (data.type === 'lagged' || data.type === 'resync') {
        // The server already coalesces and backs off lag notices; refetch at most once per 2s.
        const nowMs = Date.now();
        if (!state.lastResyncAt || nowMs - state.lastResyncAt > 2000) {
          state.lastResyncAt = nowMs;
          showToast('Some live updates were missed, so the page was refreshed from epiCradle.');
          refreshLiveData();
        }
        return;
      }
      if (data.type === 'project_closed' && data.project_id === state.activeProjectId) setProject(null);
      if (data.type === 'project_opened' || data.type === 'project_closed') {
        if (data.type === 'project_closed' && data.project_id && state.botTargetProjectId === data.project_id) {
          state.botTargetProjectId = '';
        }
        refreshSnapshot(false);
        refreshBots();
        if (state.view === 'bot' && state.activeBotSlug) {
          loadBotDetail(state.activeBotSlug);
        }
        return;
      }

      if (data.type === 'bot_update') {
        logConsole(
          data.kind === 'error' ? 'error' : (data.kind === 'needs_approval' ? 'warn' : 'info'),
          'bot',
          `@${data.bot_slug} [${data.project_name}] ${data.title}: ${data.summary}`
        );
        showToast(`[@${data.bot_slug}] ${data.title}: ${data.summary}`, data.kind === 'error');
        refreshBots();
        refreshBoard();
        refreshAttention();
        if (state.view === 'bot' && state.activeBotSlug === data.bot_slug) {
          if (state.botSubTab === 'canvases' && state.canvasEditMode === 'preview') {
            pushCanvasLiveState();
          } else {
            loadBotDetail(data.bot_slug);
          }
        } else {
          pushCanvasLiveState();
        }
        return;
      }

      if (data.type === 'board_updated') {
        logConsole('info', 'swarm', `Board updated (${data.reason || 'sync'})`);
        refreshBoard();
        refreshAttention();
        if (state.workerInspectTaskId) loadWorkerInspector(state.workerInspectTaskId);
        if (state.view === 'bot' && state.activeBotSlug) {
          if (state.botSubTab === 'canvases' && state.canvasEditMode === 'preview') {
            pushCanvasLiveState();
          } else {
            loadBotDetail(state.activeBotSlug);
          }
        } else {
          pushCanvasLiveState();
        }
        return;
      }

      if (data.type === 'knowledge_updated') {
        logConsole('info', 'swarm', `Shared Swarm Knowledge (${data.reason || 'updated'})`);
        refreshKnowledge();
        return;
      }

      if (data.type === 'bot_message_posted' && data.message) {
        const m = data.message;
        logConsole('info', 'swarm', `Mailbox @${m.from_bot} -> @${m.to_bot} [${m.kind}]: ${m.subject}`);
        refreshBoard();
        if (state.view === 'bot' && state.activeBotSlug && state.botSubTab !== 'canvases') {
          loadBotDetail(state.activeBotSlug);
        }
        pushCanvasLiveState();
        return;
      }

      if (data.type === 'canvas_updated') {
        logConsole('info', 'canvas', `Canvas ${data.slug} (${data.reason}, v${data.version})`);
        refreshCanvases();
        if (data.slug === state.activeCanvasSlug) {
          if (data.reason === 'deleted') {
            state.activeCanvasSlug = null;
            state.activeCanvasDetail = null;
            renderView();
          } else if (data.reason === 'data_updated') {
            loadCanvasDetail(data.slug, null, true);
          } else {
            loadCanvasDetail(data.slug, null, false);
          }
        } else if (state.view === 'bot' && state.activeBotSlug) {
          loadBotDetail(state.activeBotSlug);
        }
        return;
      }

      if (data.type === 'schedule_updated') {
        logConsole('info', 'schedule', `Schedule ${data.schedule_id} on @${data.bot_slug} (${data.reason})`);
        refreshBotSchedules();
        refreshBots();
        if (state.view === 'bot' && state.activeBotSlug === data.bot_slug && state.botSubTab !== 'canvases') {
          loadBotDetail(data.bot_slug);
        } else {
          pushCanvasLiveState();
        }
        return;
      }

      if (data.type === 'bot_workspace_updated') {
        refreshBots();
        if (state.view === 'bot' && state.activeBotSlug === data.bot_slug && state.botSubTab !== 'canvases') {
          loadBotDetail(data.bot_slug);
        } else {
          pushCanvasLiveState();
        }
        return;
      }

      if (data.type === 'approval_requested') {
        const pid = data.project_id;
        if (pid === '__bots__') {
          const list = state.botApprovals || [];
          if (!list.some((a) => a.call_id === data.approval.call_id)) {
            list.push(data.approval);
          }
          state.botApprovals = list;
          if (state.view === 'bot') {
            renderBotApprovals();
          }
          showToast(`Bot approval needed: ${data.approval.tool_name}`);
          return;
        }
        const list = state.approvalsByProject[pid] || [];
        if (!list.some((a) => a.call_id === data.approval.call_id)) {
          list.push(data.approval);
        }
        state.approvalsByProject[pid] = list;
        const p = state.projects.find((x) => x.id === pid);
        if (p) p.pending_approvals = list.length;
        updateChrome();
        if (pid === state.activeProjectId && state.view === 'chat') {
          renderChatMessages();
          renderApprovalBanner();
        }
        if (state.view === 'bot' && state.activeBotSlug) {
          loadBotDetail(state.activeBotSlug);
        }
        if (state.view === 'board') refreshBoard();
        refreshAttention();
        refreshBots();
        showToast(data.approval.question ? 'The model has a question for you' : `Approval needed: ${data.approval.tool_name}`);
        return;
      }

      if (data.type === 'approval_resolved') {
        const pid = data.project_id;
        if (pid === '__bots__') {
          state.botApprovals = (state.botApprovals || []).filter((a) => a.call_id !== data.call_id);
          if (state.view === 'bot') {
            renderBotApprovals();
          }
          return;
        }
        const list = (state.approvalsByProject[pid] || []).filter((a) => a.call_id !== data.call_id);
        state.approvalsByProject[pid] = list;
        const p = state.projects.find((x) => x.id === pid);
        if (p) p.pending_approvals = list.length;
        updateChrome();
        if (pid === state.activeProjectId && state.view === 'chat') {
          renderApprovalBanner();
        }
        if (state.view === 'bot' && state.activeBotSlug) {
          loadBotDetail(state.activeBotSlug);
        }
        if (state.view === 'board') refreshBoard();
        refreshAttention();
        refreshBots();
        return;
      }

      if (data.type === 'turn_finished') {
        const pid = data.project_id;
        const sid = data.session_id;
        const snapshot = state.snapshotsByProject[pid];
        if (snapshot) snapshot.running_sessions = (snapshot.running_sessions || []).filter(id => id !== sid);
        const slot = ensureStreamSlot(pid, sid);
        slot.running = false;
        slot.stopping = false;
        slot.activeTool = '';
        if (data.error) {
          logConsole('error', 'runtime', `Turn failed in session ${sid} (project ${pid}): ${data.error}`);
          // The server keeps the provider's own words out of this message. The chat's own history
          // has them, so show the reason from there once it is loaded (see below).
          if (pid !== state.activeProjectId) {
            const where = (state.projects.find((p) => p.id === pid) || {}).name || 'another project';
            showToast(`A turn failed in ${where}. Open that project to see why.`, true);
          }
        } else {
          logConsole('info', 'runtime', `Turn finished in session ${sid}: ${finishReasonLabel(data.finish_reason)}`);
        }
        if (pid === '__bots__') {
          if (data.error) showToast('A bot turn failed. Open the bot\'s chat to see why.', true);
          delete state.streamingBySession[sessionKey('__bots__', sid)];
          syncComposerRunningState();
          refreshBots();
          if (state.view === 'bot' && state.activeBotSlug) {
            loadBotDetail(state.activeBotSlug);
          }
          return;
        }
        refreshProjectList();
        if (pid === state.activeProjectId) {
          loadSessionEvents(sid, pid).then(() => {
            delete state.streamingBySession[sessionKey(pid, sid)];
            renderView();
            syncComposerRunningState();
            if (data.error) {
              const events = state.eventsBySession[sessionKey(pid, sid)] || [];
              const lastStart = events.map((e) => e.kind && e.kind.type).lastIndexOf('turn_started');
              const failure = events.slice(Math.max(lastStart, 0)).reverse().find((e) => e.kind && e.kind.type === 'error_occurred');
              showProblemToast(failure ? failure.kind.message : 'The turn failed, and the reason was not recorded. See the Dev Console.');
            }
            settleQueuedMessages(pid, sid, data.finish_reason, Boolean(data.error))
              .catch((err) => showToast(err.message, true));
          });
        } else {
          delete state.streamingBySession[sessionKey(pid, sid)];
          syncComposerRunningState();
          settleQueuedMessages(pid, sid, data.finish_reason, Boolean(data.error))
            .catch((err) => showToast(err.message, true));
        }
        return;
      }

      if (data.type === 'event' && data.envelope) {
        const pid = data.project_id || state.activeProjectId;
        const env = data.envelope;
        if (!state.tickerByProject[pid]) state.tickerByProject[pid] = [];
        state.tickerByProject[pid].unshift(env);
        if (state.tickerByProject[pid].length > 60) state.tickerByProject[pid].pop();

        const sid = env.session_id;
        const kind = env.kind || {};
        if (['turn_completed','subagent_started','subagent_completed','swarm_graph_started','swarm_node_updated'].includes(kind.type)) {
          document.dispatchEvent(new CustomEvent('swarm-update', { detail: { pid, sid } }));
        }
        if (sid && kind.type === 'checklist_updated') {
          state.liveChecklists[sessionKey(pid, sid)] = kind.items || [];
        }
        if (sid) {
          const slot = ensureStreamSlot(pid, sid);
          if (kind.type === 'turn_started') {
            slot.running = true;
            slot.stopping = false;
            slot.startedAt = slot.startedAt || Date.now();
            slot.activeTool = '';
            slot.prompt = kind.user_prompt || '';
            if (kind.refused) slot.prompt = refusedPromptText(kind);
            slot.thinking = '';
            slot.text = '';
            slot.tools = []; slot.workers = [];
            slot.queuedReads = [];
            logConsole('info', 'runtime', `Turn started in session ${sid}`);
          } else if (kind.type === 'model_input' && kind.source === 'queued_user_message') {
            const readText = queuedReadText(kind);
            if (readText) noteQueuedRead(pid, sid, readText);
          } else if (kind.type === 'assistant_delta') {
            slot.running = true;
            slot.startedAt = slot.startedAt || Date.now();
            if (kind.thinking) slot.thinking += (kind.text || '');
            else slot.text += (kind.text || '');
          } else if (kind.type === 'subagent_started') {
            (slot.workers ||= []).push(kind);
          } else if (kind.type === 'tool_call_requested' && kind.call) {
            logConsole('info', 'runtime', `Tool requested: ${kind.call.name}`);
            slot.activeTool = kind.call.name || '';
            slot.tools.push({
              id: kind.call.id,
              name: kind.call.name,
              args: kind.call.arguments,
              done: false,
              output: null,
            });
          } else if (kind.type === 'tool_call_completed') {
            if (kind.output && kind.output.is_error) {
              logConsole('warn', 'runtime', `Tool ${kind.tool_name} returned error`, kind.output.content);
            }
            const match = slot.tools.find((t) => t.id === kind.call_id)
              || slot.tools.slice().reverse().find((t) => t.name === kind.tool_name && !t.done);
            if (match) {
              match.done = true;
              match.output = kind.output;
              match.duration_ms = kind.duration_ms;
            } else {
              slot.tools.push({
                id: kind.call_id,
                name: kind.tool_name,
                done: true,
                output: kind.output,
                duration_ms: kind.duration_ms,
              });
            }
            const stillRunning = slot.tools.slice().reverse().find((t) => !t.done);
            slot.activeTool = stillRunning ? stillRunning.name : '';
          } else if (kind.type === 'error_occurred') {
            logConsole('error', 'runtime', kind.message || 'Runtime error occurred');
          } else if (kind.type === 'turn_completed') {
            slot.running = false;
            slot.stopping = false;
            slot.activeTool = '';
          }
        }

        if (pid === '__bots__') {
          if (state.view === 'bot') {
            if (kind.type === 'assistant_delta') {
              scheduleStreamRender('bot');
            } else if (kind.type === 'turn_started' || kind.type === 'subagent_started' || kind.type === 'tool_call_requested' || kind.type === 'tool_call_completed' || kind.type === 'error_occurred' || kind.type === 'turn_completed') {
              renderBotMessages();
              syncComposerRunningState();
            }
          }
          return;
        }

        if (pid === state.activeProjectId) {
          if (state.view === 'chat' && sid === activeSessionId()) {
            if (kind.type === 'assistant_delta') {
              scheduleStreamRender('chat');
            } else if (kind.type === 'turn_started' || kind.type === 'subagent_started' || kind.type === 'tool_call_requested' || kind.type === 'tool_call_completed' || kind.type === 'turn_completed'
              || (kind.type === 'model_input' && kind.source === 'queued_user_message')) {
              renderChatMessages();
              syncComposerRunningState();
            } else if (kind.type === 'checklist_updated') {
              renderChecklistStrip();
            }
          } else if (kind.type === 'action_card_created' || kind.type === 'action_card_resolved') {
            refreshSnapshot(false);
          }
          if (state.drawerOpen && state.drawerTab === 'activity') {
            renderDrawer();
          }
        }
      }
    };

    ws.onclose = (ev) => {
      if (state.ws !== ws) return;
      setWsBadge('danger', 'Offline: reconnecting…');
      document.getElementById('ws-status')?.setAttribute('title', 'The live connection to epiCradle was lost. Live updates pause until it is back; nothing you saved is lost. If this stays, check that epiCradle is still running.');
      state.wsWasDown = true;
      logConsole('warn', 'ws', `Disconnected (code=${ev.code || 'unknown'}), reconnecting in ${state.wsReconnectDelay}ms`);
      reconnectTimer = setTimeout(connectWebSocket, state.wsReconnectDelay);
      state.wsReconnectDelay = Math.min(state.wsReconnectDelay * 2, 10000);
    };
  }

  async function refreshProjectList() {
    try {
      const res = await apiFetch('/api/projects', {}, false);
      state.projects = res.projects || [];
      if (!state.activeProjectId) {
        setProject(res.default_project_id || state.projects[0]?.id);
      }
      updateChrome();
    } catch (_) {}
  }

  const latestSnapshots = new Map();
  async function refreshSnapshot(notify = false, targetProjectId = state.activeProjectId) {
    try {
      const request = Symbol();
      latestSnapshots.set(targetProjectId, request);
      const snap = await apiFetch(withProject('/api/snapshot', targetProjectId), {}, false);
      if (latestSnapshots.get(targetProjectId) !== request) return false;
      const pid = snap.project.id;
      if (!state.activeProjectId) setProject(pid);
      state.projects = snap.projects || [snap.project];
      state.snapshotsByProject[pid] = snap;
      state.approvalsByProject[pid] = snap.pending_approvals || [];
      if (Array.isArray(snap.providers) && snap.providers.length > 0 && state.discoveredProviders.length === 0) {
        state.discoveredProviders = snap.providers;
      }

      const sessions = snap.sessions || [];
      const boardItems = Array.isArray(snap.session_board) ? snap.session_board : [];
      const curSid = state.sessionsByProject[pid];
      if ((!curSid || !sessions.some((s) => s.id === curSid)) && sessions.length > 0) {
        const preferred = boardItems.find((i) => i.state !== 'archived' && !i.is_subagent)
          || boardItems.find((i) => i.state !== 'archived')
          || null;
        state.sessionsByProject[pid] = preferred ? preferred.session.id : sessions[0].id;
      }
      if (pid !== state.activeProjectId) {
        updateChrome();
        return true;
      }
      if (state.sessionsByProject[pid]) await loadSessionEvents(state.sessionsByProject[pid], pid);
      else await seedRecall(pid,null,[]);
      if (latestSnapshots.get(targetProjectId) !== request || pid !== state.activeProjectId) return false;
      updateChrome();
      renderView();
      renderDrawer();
      if (state.view === 'inspector' && state.inspectorTab === 'workspace' && pid === state.activeProjectId) refreshWorkspace();
      if (notify) showToast(`Refreshed ${snap.project.name}`);
      return true;
    } catch (err) {
      if (notify) showToast('Refresh failed: ' + err.message);
      return false;
    }
  }

  // The server pages a session's events (2000 per page by default). Fetch every page so views that
  // need the whole history (turn building, scrubber, usage) keep working on long sessions.
  async function fetchSessionEvents(sessionId, projectId) {
    const events = [];
    let meter = null;
    let after = null;
    for (let page = 0; page < 500; page += 1) {
      const query = 'include_meter=1' + (after === null ? '' : `&after=${after}`);
      const payload = await apiFetch(
        withProject(`/api/sessions/${encodeURIComponent(sessionId)}/events?${query}`, projectId),
        {},
        false
      );
      const batch = Array.isArray(payload) ? payload : ((payload && payload.events) || []);
      events.push(...batch);
      if (payload && !Array.isArray(payload) && payload.meter && !meter) meter = payload.meter;
      if (Array.isArray(payload) || !payload.has_more || batch.length === 0) break;
      after = payload.next_after ?? batch[batch.length - 1].seq;
    }
    return { events, meter };
  }

  async function loadSessionEvents(sessionId, projectId = state.activeProjectId) {
    if (!sessionId) return;
    try {
      const { events, meter } = await fetchSessionEvents(sessionId, projectId);
      if (meter) {
        state.sessionMeters[sessionKey(projectId, sessionId)] = meter;
      } else {
        delete state.sessionMeters[sessionKey(projectId, sessionId)];
      }
      state.eventsBySession[sessionKey(projectId, sessionId)] = events;
      if (projectId === state.activeProjectId && sessionId === activeSessionId()) await seedRecall(projectId, sessionId, events);
      if (projectId === state.activeProjectId && sessionId === activeSessionId() && events.length > 0) {
        state.scrubSeq = events[events.length - 1].seq;
      }
    } catch (_) {
      delete state.sessionMeters[sessionKey(projectId, sessionId)];
    }
  }

  async function loadProjectFiles(dir = state.fileBrowserDir) {
    try {
      const pid = state.activeProjectId;
      const res = await apiFetch(`/api/files?path=${encodeURIComponent(dir)}`);
      if (pid !== state.activeProjectId) return;
      state.fileBrowserDir = res.dir;
      state.fileListing = res;
      if (state.drawerTab === 'files') renderDrawer();
    } catch (err) {
      showToast('Files error: ' + err.message);
    }
  }

  function setProject(pid) {
    if (state.activeProjectId === pid) return;
    document.querySelectorAll('[data-toast-project]').forEach(el => el.remove());
    state.activeProjectId = pid;
    state.selectedCrewmateSlug = '';
    state.briefingMd = state.evalReport = state.mcpCatalogData = state.workspace = null;
    state.selectedArtifact = state.fileListing = state.selectedFileContent = null;
    state.fileBrowserDir = '.';
    state.editingTurn = null;
    state.pendingImages = [];
    state.scrubSeq = 0;
    document.getElementById('drawer-body').replaceChildren();
    renderView();
  }

  async function selectSession(sid) {
    state.activeBotSlug = null;
    state.selectedCrewmateSlug = '';
    if (sid !== activeSessionId()) state.pendingImages = [];
    state.sessionsByProject[state.activeProjectId] = sid;
    state.view = 'chat';
    updateChrome();
    renderView();
    renderDrawer();
    await loadSessionEvents(sid);
    if (state.view === 'chat' && sid === activeSessionId()) renderView();
  }

  async function selectProject(projectId) {
    state.activeBotSlug = null;
    state.sessionModelEditorOpen = false;
    if (state.view === 'bot') state.view = 'chat';
    setProject(projectId);
    updateChrome();
    await refreshSnapshot(false, projectId);
    if (state.drawerOpen && state.drawerTab === 'files') {
      await loadProjectFiles('.');
    }
  }

  async function refreshBots(autoSelectLead = false) {
    try {
      const res = await apiFetch('/api/bots', {}, false);
      state.bots = res.bots || [];
      if (autoSelectLead && state.view === 'bot' && state.bots.length > 0) {
        const hasActive = state.bots.some((b) => b.slug === state.activeBotSlug);
        if (!hasActive) {
          const lead = state.bots.find((b) => b.slug === 'lead') || state.bots[0];
          state.activeBotSlug = lead.slug;
        }
        if (state.activeBotSlug) {
          await loadBotDetail(state.activeBotSlug);
        }
      }
      updateChrome();
    } catch (_) {}
  }

  async function refreshBoard() {
    try {
      state.boardData = await apiFetch('/api/board', {}, false);
      state.boardError = null;
    } catch (err) {
      state.boardData = null;
      state.boardError = err.message;
    }
    updateChrome();
    if (state.view === 'board') renderView();
    pushCanvasLiveState();
  }

  async function refreshCanvases() {
    try {
      const res = await apiFetch('/api/canvases', {}, false);
      state.canvases = res.canvases || [];
      if (!state.activeCanvasSlug && state.canvases.length > 0) {
        state.activeCanvasSlug = state.canvases[0].slug;
        await loadCanvasDetail(state.activeCanvasSlug, null, false);
      }
      updateChrome();
      if (state.view === 'canvases' && !state.canvasIframe) renderView();
    } catch (_) {}
  }

  async function refreshAttention() {
    const seq = ++state.attentionLoadSeq;
    try {
      const data = await apiFetch('/api/attention', {}, false);
      if (seq !== state.attentionLoadSeq) return;
      state.attentionData = data;
      updateChrome();
      if (state.view === 'attention') renderView();
    } catch (_) {}
  }

  async function refreshKnowledge() {
    try {
      const res = await apiFetch('/api/knowledge', {}, false);
      state.knowledgeEntries = res.entries || [];
      updateChrome();
      if (state.view === 'inspector' && state.inspectorTab === 'knowledge') renderView();
    } catch (_) {}
  }

  async function refreshMcpCatalog() {
    try {
      const pid = state.activeProjectId;
      const result = await apiFetch('/api/mcp/catalog');
      if (pid !== state.activeProjectId) return;
      state.mcpCatalogData = result;
      if (state.view === 'inspector' && state.inspectorTab === 'mcp') renderView();
    } catch (_) {}
  }

  async function refreshBotSchedules() {
    try {
      const res = await apiFetch('/api/bot-schedules', {}, false);
      state.botSchedules = res.schedules || [];
      pushCanvasLiveState();
    } catch (_) {}
  }

  async function loadCanvasDetail(slug, version = null, dataOnly = false) {
    if (!slug) return;
    const seq = ++state.canvasLoadSeq;
    try {
      const q = version ? `?version=${encodeURIComponent(version)}` : '';
      const res = await apiFetch(`/api/canvases/${encodeURIComponent(slug)}${q}`, {}, false);
      if (seq !== state.canvasLoadSeq) return;
      state.activeCanvasSlug = slug;
      state.activeCanvasDetail = res.canvas || null;
      state.canvasError = '';
      if (dataOnly && state.canvasIframe && state.canvasIframe.contentWindow && state.canvasEditMode === 'preview') {
        pushCanvasLiveState();
        return;
      }
      if (state.view === 'canvases' || (state.view === 'bot' && state.botSubTab === 'canvases')) {
        renderView();
      }
    } catch (err) {
      logConsole('error', 'canvas', `Failed loading canvas ${slug}: ${err.message}`);
    }
  }

  function buildCanvasLiveState() {
    const activeDetail = state.activeBotSlug ? state.botDetailsBySlug[state.activeBotSlug] : null;
    return {
      board: state.boardData,
      bots: state.bots || [],
      projects: state.projects || [],
      schedules: state.botSchedules || [],
      signals: (activeDetail && activeDetail.signals) || [],
      todos: (activeDetail && activeDetail.todos) || [],
    };
  }

  function pushCanvasLiveState() {
    const frame = state.canvasIframe;
    if (!frame || !frame.contentWindow || !state.canvasChannelId) return;
    const cv = state.activeCanvasDetail;
    frame.contentWindow.postMessage({
      type: 'epicradle:state',
      channelId: state.canvasChannelId,
      data: (cv && cv.data) || {},
      state: buildCanvasLiveState(),
    }, '*');
  }

  async function loadBotDetail(slug) {
    if (!slug) return;
    try {
      const detail = await apiFetch(`/api/bots/${encodeURIComponent(slug)}`, {}, false);
      state.botDetailsBySlug[slug] = detail;
      state.botApprovals = detail.pending_approvals || [];
      const eff = detail && detail.effective_models;
      if (eff) {
        discoverMissingProvidersForSpecs([eff.orchestrator || '', eff.worker || '']);
      }
      if (state.view === 'bot' && state.activeBotSlug === slug) {
        renderView();
      }
    } catch (err) {
      logConsole('error', 'bot', `Failed loading bot @${slug}: ${err.message}`);
    }
  }

  async function selectBot(slug) {
    state.activeBotSlug = slug;
    state.sessionModelEditorOpen = false;
    state.view = 'bot';
    updateChrome();
    renderView();
    await loadBotDetail(slug);
  }

  const CUSTOM_MODEL_SENTINEL = '__custom__';
  const KNOWN_PROVIDERS_FALLBACK = new Set([
    'anthropic', 'openai', 'openai-chat', 'gemini', 'bedrock', 'vertex',
    'ollama', 'lmstudio', 'llamacpp', 'groq', 'deepseek', 'together', 'fireworks', 'xai',
  ]);

  function providerInfo(providerId) {
    const pid = String(providerId || '').trim().toLowerCase();
    return (state.discoveredProviders || []).find((p) => p.id === pid) || null;
  }

  function providerDisplayLabel(providerId) {
    const found = providerInfo(providerId);
    return found ? found.label : (providerId || '');
  }

  function isKnownProviderPrefix(prefix) {
    const norm = String(prefix || '').trim().toLowerCase();
    if (!norm) return false;
    if ((state.discoveredProviders || []).some((p) => p.id === norm)) return true;
    return norm.startsWith('lmstudio@') || KNOWN_PROVIDERS_FALLBACK.has(norm);
  }

  function parseModelSpecClient(spec) {
    const trimmed = String(spec || '').trim();
    if (!trimmed) return { provider: '', model: '' };
    const slash = trimmed.indexOf('/');
    if (slash > 0) {
      const rawPrefix = trimmed.slice(0, slash).trim().toLowerCase();
      const prefix = rawPrefix === 'openai-responses' ? 'openai' : rawPrefix;
      const rest = trimmed.slice(slash + 1).trim();
      if (isKnownProviderPrefix(prefix) && rest) {
        return { provider: prefix, model: rest };
      }
    }
    return { provider: '', model: trimmed };
  }

  function formatModelOptionLabel(m) {
    const tags = [];
    if (m.provider === 'lmstudio' || m.provider?.startsWith('lmstudio@')) {
      tags.push(m.loaded ? 'loaded' : (m.local ? 'local' : 'remote'));
    } else if (m.local) {
      tags.push(m.loaded ? 'loaded' : 'local');
    } else if (m.is_inference_profile) {
      tags.push('profile');
    } else {
      tags.push('cloud');
    }
    if (m.quantization) tags.push(m.quantization);
    if (m.context_window && m.context_window >= 1000) {
      tags.push(`${Math.round(m.context_window / 1000)}k ctx`);
    }
    return `${m.model}  [${tags.join(' · ')}]`;
  }

  function updateRoleSuggestions() {
    document.getElementById('role-model-specs').innerHTML = state.discoveredModels
      .map(m => `<option value="${esc(m.spec)}"></option>`).join('');
  }

  function roleOverrides(prefix, classes) {
    return ['lite', 'reviewer'].map(role => {
      const fallback = role === 'lite' ? 'Coder' : 'Orchestrator';
      const hint = prefix === 'cfg' ? 'Inherit ' + fallback : 'Inherit defaults';
      return `<label class="field">
        <span class="muted">${role === 'lite' ? 'Lite' : 'Reviewer'} · provider/model</span>
        <input id="${prefix}-role-${role}" type="text" list="role-model-specs" autocomplete="off"
          placeholder="${hint}" value="${esc(classes[role] || '')}" />
      </label>`;
    }).join('');
  }

  function readRoleOverrides(prefix) {
    return Object.fromEntries(['lite', 'reviewer'].map(role =>
      [role, document.getElementById(prefix + '-role-' + role).value.trim() || null]));
  }

  function replaceModelsByProvider(models) {
    updateRoleSuggestions();
    const grouped = {};
    for (const m of models || []) {
      const pid = String(m.provider || '').trim().toLowerCase();
      if (!pid) continue;
      if (!grouped[pid]) grouped[pid] = [];
      grouped[pid].push(m);
    }
    // A full discovery replaces listings, including providers that disappeared.
    state.modelsByProvider = grouped;
    state.providerErrors = {};
  }

  function inheritProviderLabelText(parentProvId, emptyLabel = 'Inherit Orchestrator Provider') {
    const pid = String(parentProvId || '').trim().toLowerCase();
    return pid ? `Inherit (${providerDisplayLabel(pid)})` : emptyLabel;
  }

  function buildProviderOptionsHtml(selectedProvider, opts = {}) {
    const sel = String(selectedProvider || '').trim().toLowerCase();
    const blankLabel = opts.inheritProviderLabel || opts.emptyLabel || 'Select provider…';
    let html = `<option value=""${sel === '' ? ' selected' : ''}>${esc(blankLabel)}</option>`;

    const seen = new Set();
    for (const p of state.discoveredProviders || []) {
      seen.add(p.id);
      const badge = p.configured
        ? (p.local ? 'local' : 'configured')
        : (p.requires_api_key ? 'needs key' : 'local');
      html += `<option value="${esc(p.id)}"${p.id === sel ? ' selected' : ''}>${esc(p.label)} (${badge})</option>`;
    }
    if (sel !== '' && !seen.has(sel)) {
      html += `<option value="${esc(sel)}" selected>${esc(sel)}</option>`;
    }
    return html;
  }

  function buildModelsForProviderHtml(providerId, currentVal, opts = {}) {
    const pid = String(providerId || '').trim().toLowerCase();
    const includeCustom = opts.includeCustom !== false;
    const current = String(currentVal || '').trim();

    if (!pid) {
      return `<option value=""${current === '' ? ' selected' : ''}>Choose provider first…</option>`;
    }

    if (state.loadingProviders[pid]) {
      let html = `<option value=""${current === '' ? ' selected' : ''}>Loading ${esc(providerDisplayLabel(pid))} models…</option>`;
      if (current !== '') {
        html += `<option value="${esc(current)}" selected>${esc(current)}</option>`;
      }
      if (includeCustom) {
        html += `<option value="${CUSTOM_MODEL_SENTINEL}">Custom model id…</option>`;
      }
      return html;
    }

    const items = state.modelsByProvider[pid] || [];
    const err = state.providerErrors[pid];
    let html = '';
    if (items.length > 0) {
      html += `<option value=""${current === '' ? ' selected' : ''}>${esc(opts.emptyModelLabel || 'Select model…')}</option>`;
    }

    let foundCurrent = current === '';
    for (const m of items) {
      if (m.spec === current) foundCurrent = true;
      html += `<option value="${esc(m.spec)}"${m.spec === current ? ' selected' : ''}>${esc(formatModelOptionLabel(m))}</option>`;
    }

    if (items.length === 0) {
      const msg = err ? `Unable to find models — ${err}` : 'Unable to find models (click ↻ or custom)';
      html += `<option value="" disabled${current === '' ? ' selected' : ''}>${esc(msg)}</option>`;
    }

    if (current !== '' && !foundCurrent) {
      html += `<option value="${esc(current)}" selected>${esc(current)} (configured)</option>`;
    }
    if (includeCustom) {
      html += `<option value="${CUSTOM_MODEL_SENTINEL}">Custom model id…</option>`;
    }
    return html;
  }

  function updatePickerStatusEl(statusEl, providerId) {
    if (!statusEl) return;
    const pid = String(providerId || '').trim().toLowerCase();
    if (!pid) {
      statusEl.textContent = '';
      statusEl.className = 'picker-status hidden';
      return;
    }
    if (state.loadingProviders[pid]) {
      statusEl.textContent = `Querying ${providerDisplayLabel(pid)} for live models…`;
      statusEl.className = 'picker-status';
      return;
    }
    const err = state.providerErrors[pid];
    if (err) {
      statusEl.textContent = `Unable to find models: ${err}`;
      statusEl.className = 'picker-status is-error';
      return;
    }
    const cached = state.modelsByProvider[pid];
    if (Array.isArray(cached) && cached.length === 0) {
      statusEl.textContent = `Unable to find models for ${providerDisplayLabel(pid)}. Check runtime or credentials.`;
      statusEl.className = 'picker-status is-error';
      return;
    }
    statusEl.textContent = '';
    statusEl.className = 'picker-status hidden';
  }

  function syncProviderModelPair(provSel, modelSel, customEl, statusEl, value, opts = {}) {
    if (!provSel || !modelSel) return;
    const val = String(value || '').trim();
    const parsed = parseModelSpecClient(val);
    const parentProv = String(opts.inheritFromProv || '').trim().toLowerCase();

    let provId = '';
    if (opts.overrideProvider !== undefined) {
      provId = String(opts.overrideProvider || '').trim().toLowerCase();
    } else if (opts.preserveProv) {
      provId = provSel.value.trim().toLowerCase();
    } else {
      provId = parsed.provider;
    }

    const wasCustom = Boolean(
      opts.preserveProv
      && customEl
      && modelSel.value === CUSTOM_MODEL_SENTINEL
      && (document.activeElement === customEl || customEl.value.trim() !== '')
    );

    provSel.innerHTML = buildProviderOptionsHtml(provId, {
      inheritProviderLabel: opts.inheritProviderLabel,
      emptyLabel: opts.emptyLabel,
    });
    provSel.value = provId;

    const effectiveProv = provId || parentProv;

    if (wasCustom) {
      modelSel.innerHTML = buildModelsForProviderHtml(effectiveProv, '', opts);
      modelSel.value = CUSTOM_MODEL_SENTINEL;
      customEl.classList.remove('hidden');
      updatePickerStatusEl(statusEl, effectiveProv);
      return;
    }

    const effectiveModelVal = (opts.overrideProvider !== undefined && parsed.provider !== effectiveProv) ? '' : val;
    modelSel.innerHTML = buildModelsForProviderHtml(effectiveProv, effectiveModelVal, opts);
    if (effectiveModelVal !== '' && (!opts.overrideProvider || parsed.provider === effectiveProv)) {
      modelSel.value = effectiveModelVal;
    } else if (!effectiveProv || (state.modelsByProvider[effectiveProv] && state.modelsByProvider[effectiveProv].length > 0)) {
      if (effectiveModelVal === '' && modelSel.options.length > 0 && !modelSel.options[0].disabled) {
        modelSel.value = '';
      }
    }
    if (customEl) {
      if (modelSel.value === CUSTOM_MODEL_SENTINEL) {
        customEl.classList.remove('hidden');
      } else {
        customEl.value = '';
        customEl.classList.add('hidden');
      }
    }
    updatePickerStatusEl(statusEl, effectiveProv);
  }

  function discoverMissingProvidersForSpecs(specs, extraProviders = []) {
    const needed = new Set();
    for (const sp of specs || []) {
      const pid = parseModelSpecClient(sp).provider;
      if (pid) needed.add(pid);
    }
    for (const ep of extraProviders || []) {
      const pid = String(ep || '').trim().toLowerCase();
      if (pid) needed.add(pid);
    }
    for (const pid of needed) {
      if (!(pid in state.modelsByProvider) && !state.loadingProviders[pid]) {
        discoverModelsForProvider(pid, true);
      }
    }
  }

  function readProviderModelValue(provId, modelId, customId, inheritedProvId = '') {
    const provSel = provId ? document.getElementById(provId) : null;
    const sel = document.getElementById(modelId);
    const cust = customId ? document.getElementById(customId) : null;
    if (!sel) return '';
    if (sel.value === CUSTOM_MODEL_SENTINEL) {
      const raw = cust ? cust.value.trim() : '';
      if (!raw) return '';
      const pVal = (provSel ? provSel.value.trim().toLowerCase() : '')
        || String(inheritedProvId || '').trim().toLowerCase();
      if (pVal && !parseModelSpecClient(raw).provider) {
        return `${pVal}/${raw}`;
      }
      return raw;
    }
    return sel.value.trim();
  }

  function toggleCustomModelInput(selectEl) {
    const targetId = selectEl && selectEl.dataset && selectEl.dataset.customTarget;
    if (!targetId) return false;
    const cust = document.getElementById(targetId);
    if (!cust) return false;
    if (selectEl.value === CUSTOM_MODEL_SENTINEL) {
      cust.classList.remove('hidden');
      cust.focus();
      return true;
    }
    cust.classList.add('hidden');
    return false;
  }

  function activeSessionObj() {
    const s = activeSnapshot();
    const sid = activeSessionId();
    if (!s || !sid) return null;
    return (s.sessions || []).find((ss) => ss.id === sid) || null;
  }

  function formatSessionStatePill(item) {
    if (!item) return { cls: 'state-ready', txt: 'Ready' };
    if (item.state === 'working') {
      if (item.active_tool) return { cls: 'state-working', txt: `● ${item.active_tool}` };
      if (item.active_children > 0) return { cls: 'state-working', txt: `● ${item.active_children} workers` };
      return { cls: 'state-working', txt: '● Working' };
    }
    if (item.state === 'needs_approval') {
      return { cls: 'state-approval', txt: `▲ Approval (${item.pending_approvals || 1})` };
    }
    if (item.state === 'needs_input') {
      return { cls: 'state-input', txt: `◆ Input (${item.pending_cards || 1})` };
    }
    if (item.state === 'archived') {
      return { cls: 'state-archived', txt: 'Archived' };
    }
    return { cls: 'state-ready', txt: 'Ready' };
  }

  function renderSidebarSessionRow(item, activeSid, extraClass = '') {
    const ss = item.session;
    const isAct = ss.id === activeSid && state.view === 'chat';
    const shortModel = String(ss.model || '').split('/').slice(-1)[0];
    const pill = formatSessionStatePill(item);
    const clsTag = item.owner_bot
      ? `@${item.owner_bot}${ss.agent_class ? `/${ss.agent_class}` : ''}`
      : (item.crewmate_slug ? `@${item.crewmate_slug}` : (ss.agent_class || ''));
    const stopBtn = item.state === 'working'
      ? `<button type="button" class="sess-act-btn" data-sess-action="stop" data-sess-id="${esc(ss.id)}" title="Stop turn">■</button>`
      : '';
    const archTitle = item.state === 'archived' ? 'Restore chat' : 'Archive chat';
    const archSym = item.state === 'archived' ? '↺' : '×';
    const archMode = item.state === 'archived' ? 'revive' : 'archive';
    const icon = item.is_subagent ? '⚙' : '💬';

    return `<div class="session-row${isAct ? ' active' : ''}${extraClass ? ' ' + extraClass : ''}" data-select-session="${esc(ss.id)}">
      <div class="session-row-top">
        <button type="button" class="session-row-title" title="${esc(ss.title)}">${icon} ${esc(ss.title)}</button>
        <div class="session-row-actions">
          ${stopBtn}
          <button type="button" class="sess-act-btn" data-sess-action="rename" data-sess-id="${esc(ss.id)}" data-sess-title="${esc(ss.title)}" title="Rename chat">✎</button>
          <button type="button" class="sess-act-btn" data-sess-action="${archMode}" data-sess-id="${esc(ss.id)}" title="${archTitle}">${archSym}</button>
        </div>
      </div>
      <div class="session-row-meta">
        <span class="state-pill ${pill.cls}">${esc(pill.txt)}</span>
        <span class="mono" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${clsTag ? `${esc(clsTag)} · ` : ''}${esc(shortModel)}</span>
      </div>
      ${ss.intent_summary ? `<div class="session-intent" title="${esc(ss.intent_summary)}">${esc(ss.intent_summary)}</div>` : ''}
    </div>`;
  }

  function buildNestedSessionsHtml(s) {
    if (!s || !Array.isArray(s.session_board)) {
      return '<div class="muted" style="font-size:11.5px;padding:3px 4px;">No chats yet</div>';
    }

    const pid = (s.project && s.project.id) || state.activeProjectId || 'default';
    const all = s.session_board;
    const archivedCount = all.filter((i) => i.state === 'archived').length;
    const visible = state.showArchivedSessions ? all : all.filter((i) => i.state !== 'archived');

    const userSessions = visible.filter((i) => !i.is_subagent);
    const subagentSessions = visible.filter((i) => i.is_subagent);
    const activeSubs = subagentSessions.filter((i) => i.state === 'working' || i.state === 'needs_approval').length;
    const subExpanded = Boolean(state.expandedSubagentsByProject[pid]) || activeSubs > 0;

    const headHtml = `<div class="project-sessions-head">
      <span>CHATS (${userSessions.length})</span>
      <div class="row-gap">
        ${archivedCount > 0 ? `<button type="button" class="btn btn-xs btn-ghost" data-toggle-archived="1">${state.showArchivedSessions ? `Hide (${archivedCount})` : `Archived (${archivedCount})`}</button>` : ''}
        <button type="button" class="btn btn-xs" data-new-session="1">+ New</button>
      </div>
    </div>`;

    const activeSid = activeSessionId();
    const userHtml = userSessions.length === 0
      ? '<div class="muted" style="font-size:11.5px;padding:3px 4px;">No chats yet. Click + New or type a prompt.</div>'
      : `<div class="session-board-list">${userSessions.map((item) => renderSidebarSessionRow(item, activeSid)).join('')}</div>`;

    let subHtml = '';
    if (subagentSessions.length > 0) {
      const subBadge = activeSubs > 0 ? ` · ${activeSubs} active` : '';
      subHtml = `<button type="button" class="subagent-section-head" data-toggle-subagents="${esc(pid)}">
        <span>⚙ Workers (${subagentSessions.length}${subBadge})</span>
        <span>${subExpanded ? '▾' : '▸'}</span>
      </button>
      ${subExpanded ? `<div class="session-board-list">${subagentSessions.map((item) => renderSidebarSessionRow(item, activeSid, 'subagent-row')).join('')}</div>` : ''}`;
    }

    return `${headHtml}${userHtml}${subHtml}`;
  }

  function configuredSessionModel(session, snapshot) {
    return session?.model_classes?.orchestrator || session?.model || snapshot?.model_classes?.orchestrator || snapshot?.model_name || '';
  }

  function updateChrome() {
    const s = activeSnapshot();
    const projects = state.projects || [];
    const activeProj = projects.find((p) => p.id === state.activeProjectId) || (s && s.project);
    const activeSess = activeSessionObj();

    const headerBadge = document.getElementById('header-project-badge');
    const headerModelBtn = document.getElementById('header-model');
    if (headerModelBtn) {
      const configured = configuredSessionModel(activeSess, s);
      headerModelBtn.textContent = configured ? 'Model · ' + configured : 'No model chosen: click to choose one';
      headerModelBtn.classList.toggle('model-unset-btn', !configured);
    }
    if (state.view === 'bot' && state.activeBotSlug) {
      const botObj = (state.bots || []).find((b) => b.slug === state.activeBotSlug);
      const detail = state.botDetailsBySlug[state.activeBotSlug];
      const eff = detail && detail.effective_models;
      const effOrch = (eff && eff.orchestrator) || (s && ((s.model_classes && s.model_classes.orchestrator) || s.model_name)) || '';
      const effWorker = (eff && eff.worker) || (s && s.model_classes && s.model_classes.coder) || '';
      if (headerBadge) headerBadge.textContent = `🤖 @${state.activeBotSlug}${botObj && botObj.project_ids && botObj.project_ids.length > 0 ? ` · ${botObj.project_ids.length} project(s)` : ` · ${projects.length} project(s)`}`;
      if (headerModelBtn) {
        const shortW = effWorker && effWorker !== effOrch ? ` · W:${effWorker.split('/').slice(-1)[0]}` : '';
        headerModelBtn.textContent = effOrch ? `Model · ${effOrch}${shortW}` : 'No model chosen: click to choose one';
        headerModelBtn.classList.toggle('model-unset-btn', !effOrch);
      }
    } else if (state.view === 'board') {
      if (headerBadge) headerBadge.textContent = `▦ Board · ${projects.length} project(s)`;
      const shownModel = (s && ((s.model_classes && s.model_classes.orchestrator) || s.model_name)) || '';
      if (headerModelBtn) {
        headerModelBtn.textContent = shownModel ? `Configured · ${shownModel}` : 'No model chosen: click to choose one';
        headerModelBtn.classList.toggle('model-unset-btn', !shownModel);
      }
    } else if (state.view === 'canvases') {
      if (headerBadge) headerBadge.textContent = `◰ Living Canvases · ${(state.canvases || []).length} canvas(es)`;
      const shownModel = (s && ((s.model_classes && s.model_classes.orchestrator) || s.model_name)) || '';
      if (headerModelBtn) {
        headerModelBtn.textContent = shownModel ? `Configured · ${shownModel}` : 'No model chosen: click to choose one';
        headerModelBtn.classList.toggle('model-unset-btn', !shownModel);
      }
    } else if (state.view === 'attention') {
      if (headerBadge) headerBadge.textContent = `★ Attention Queue · ${(state.attentionData && state.attentionData.total_count) || 0} item(s)`;
    } else if (state.view === 'inspector') {
      if (headerBadge) headerBadge.textContent = '⌘ System Inspector';
    } else {
      if (headerBadge) headerBadge.textContent = activeProj ? `📁 ${activeProj.name}` : '—';
    }

    if (s) {
      document.querySelectorAll('#policy-mode-group .pill').forEach((btn) => {
        btn.classList.toggle('active', btn.dataset.mode === s.approval_mode);
        btn.setAttribute('aria-pressed', String(btn.dataset.mode === s.approval_mode));
      });
      const trustBtn = document.getElementById('trust-toggle-btn');
      const trusted = Boolean(s.policy_snapshot && s.policy_snapshot.repo_trusted);
      trustBtn.setAttribute('aria-pressed', String(trusted));
      trustBtn.setAttribute('aria-disabled', String(pendingTrust.has(state.activeProjectId)));
      trustBtn.textContent = trusted ? 'Trusted' : 'Untrusted';
      trustBtn.classList.toggle('active', trusted);
      const projTitle = (s.project && s.project.name) || 'active project';
      trustBtn.title = trusted
        ? `Workspace "${projTitle}" is trusted (enables Auto mode, LSP, MCP & .epicradle scripts). Click to untrust.`
        : `Workspace "${projTitle}" is untrusted (mutating ops require approval; .epicradle scripts & LSP blocked). Click to trust.`;
      document.getElementById('taint-badge').classList.toggle('hidden', !(s.policy_snapshot && s.policy_snapshot.tainted));

      const userSessionsCount = (s.session_board || []).filter((i) => !i.is_subagent && i.state !== 'archived').length;
      const setTxt = (id, v) => { const el = document.getElementById(id); if (el) el.textContent = String(v); };
      setTxt('nav-chat-count', userSessionsCount);
      setTxt('nav-inspector-count', (state.knowledgeEntries || []).length);
    }

    const attTotal = (state.attentionData && state.attentionData.total_count) || 0;
    const railAttPill = document.getElementById('rail-attention-pill');
    if (railAttPill) railAttPill.textContent = String(attTotal);
    const quickAttBtn = document.getElementById('open-attention-quick-btn');
    if (quickAttBtn) {
      quickAttBtn.classList.toggle('active', state.view === 'attention');
      quickAttBtn.classList.toggle('has-items', attTotal > 0);
    }

    const bCounts = (state.boardData && state.boardData.counts) || {};
    const openBoardCount = (bCounts.backlog || 0) + (bCounts.ready || 0) + (bCounts.in_progress || 0) + (bCounts.in_review || 0) + (bCounts.blocked || 0) + (bCounts.failed || 0);
    const navBoardCountEl = document.getElementById('nav-board-count');
    if (navBoardCountEl) navBoardCountEl.textContent = state.boardData ? String(openBoardCount) : '—';
    const railBoardPillEl = document.getElementById('rail-board-pill');
    if (railBoardPillEl) {
      const inProg = bCounts.in_progress || 0;
      railBoardPillEl.textContent = !state.boardData ? '—' : inProg > 0 ? `${inProg} active · ${openBoardCount}` : String(openBoardCount);
    }
    const quickBoardBtn = document.getElementById('open-board-quick-btn');
    if (quickBoardBtn) quickBoardBtn.classList.toggle('active', state.view === 'board');

    const totalCanvases = (state.canvases || []).length;
    const navCanvasesEl = document.getElementById('nav-canvases-count');
    if (navCanvasesEl) navCanvasesEl.textContent = String(totalCanvases);
    const railCanvasesEl = document.getElementById('rail-canvases-pill');
    if (railCanvasesEl) railCanvasesEl.textContent = String(totalCanvases);
    const quickCanvasesBtn = document.getElementById('open-canvases-quick-btn');
    if (quickCanvasesBtn) quickCanvasesBtn.classList.toggle('active', state.view === 'canvases');

    const blist = document.getElementById('bot-list');
    if (blist) {
      blist.innerHTML = (state.bots || []).map((b) => {
        const isAct = state.view === 'bot' && state.activeBotSlug === b.slug;
        const needAttention = (b.pending_worker_approvals_count || 0) > 0 || (b.in_review_count || 0) > 0;
        const ledCls = (b.running || b.active_tasks_count > 0)
          ? 'led-pulse'
          : (needAttention ? 'led-warn' : (b.unread_signals_count > 0 ? 'led-ok' : 'led-idle'));
        const apBadge = (b.pending_worker_approvals_count || 0) > 0
          ? `<span class="tag tag-danger" title="Worker approval needed">${esc(b.pending_worker_approvals_count)}!</span>`
          : '';
        const revBadge = (b.in_review_count || 0) > 0
          ? `<span class="tag tag-warn" title="Tasks in review">${esc(b.in_review_count)} rev</span>`
          : '';
        const unreadMsg = (b.unread_messages_count || 0) > 0
          ? `<span class="tag tag-accent" title="Unread peer messages">✉${esc(b.unread_messages_count)}</span>`
          : '';
        const unread = b.unread_signals_count > 0
          ? `<span class="tag tag-ok" title="Unread updates">${esc(b.unread_signals_count)}</span>`
          : '';
        const live = b.live_tasks_count > 0
          ? `<span class="tag" title="Active worker sessions">${esc(b.live_tasks_count)}</span>`
          : '';
        return `<button type="button" class="bot-row${isAct ? ' active' : ''}" data-select-bot="${esc(b.slug)}" title="${esc(b.role)}">
          <div class="bot-row-top">
            <span><span class="led ${ledCls}"></span> ${esc(b.display_name)}</span>
            <span class="row-gap">${apBadge}${revBadge}${unreadMsg}${live}${unread}</span>
          </div>
          <div class="bot-row-role mono">@${esc(b.slug)} • ${esc(b.role)}</div>
        </button>`;
      }).join('') || '<div class="muted" style="font-size:11.5px; padding:2px 4px;">No bots yet</div>';
    }

    const plist = document.getElementById('project-list');
    plist.innerHTML = projects.map((p) => {
      const isAct = p.id === state.activeProjectId && state.view !== 'bot';
      const ledCls = p.running_turns > 0 ? 'led-pulse' : (p.pending_approvals > 0 ? 'led-warn' : 'led-idle');
      const badge = p.pending_approvals > 0 ? `<span class="tag tag-warn">${esc(p.pending_approvals)}!</span>` : '';
      const untrustedTag = p.repo_trusted === false
        ? `<span class="tag" title="Workspace untrusted — click Trust in topbar to enable Auto mode, LSP, MCP & .epicradle scripts">🔒</span>`
        : '';
      const closeBtn = projects.length > 1
        ? `<button type="button" class="project-close" data-close-project="${esc(p.id)}" title="Close project">×</button>`
        : '';
      const nestedHtml = (isAct && s)
        ? `<div class="project-sessions-nest">${buildNestedSessionsHtml(s)}</div>`
        : '';
      return `<div class="project-group">
        <div class="project-card${isAct ? ' active' : ''}" data-select-project="${esc(p.id)}" title="Workspace folder: ${esc(p.path)}${p.repo_trusted === false ? ' (untrusted)' : ' (trusted)'}">
          <button type="button" class="project-card-main" aria-current="${isAct}">
            <span class="project-title-row">
              <span class="led ${ledCls}"></span>
              <span>📁 ${esc(p.name)}</span>
              ${untrustedTag}${badge}
            </span>
            <span class="project-path">${esc(p.path)}</span>
          </button>
          ${closeBtn}
        </div>
        ${nestedHtml}
      </div>`;
    }).join('');

    document.querySelectorAll('#nav-list .nav-item').forEach((btn) => {
      btn.classList.toggle('active', btn.dataset.view === state.view);
    });
    const drawer = document.getElementById('context-drawer');
    drawer.classList.toggle('hidden', !state.drawerOpen);
    document.getElementById('toggle-drawer-btn').setAttribute('aria-expanded', String(state.drawerOpen && !state.focusMode));
    document.querySelectorAll('#drawer-tabs .drawer-tab').forEach((t) => {
      t.classList.toggle('active', t.dataset.dtab === state.drawerTab);
    });
  }

  let codeBlockSeq = 0;
  function renderInlineMarkdown(escapedLine) {
    const inlineCodes = [];
    let s = String(escapedLine || '').replace(/`([^`]+)`/g, (_, body) => {
      const idx = inlineCodes.length;
      inlineCodes.push(`<code class="inline-code">${body}</code>`);
      return `\u0001IC${idx}\u0001`;
    });
    s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/gi, (_, label, url) => (
      `<a href="${url}" target="_blank" rel="noopener noreferrer">${label}</a>`
    ));
    s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
    s = s.replace(/~~([^~]+)~~/g, '<del>$1</del>');
    s = s.replace(/(^|[^*])\*([^*\n]+)\*(?!\*)/g, '$1<em>$2</em>');
    s = s.replace(/\u0001IC(\d+)\u0001/g, (_, i) => inlineCodes[Number(i)] || '');
    return s;
  }

  const CODE_KEYWORDS = new Set([
    'async', 'await', 'break', 'case', 'catch', 'class', 'const', 'continue', 'crate', 'default',
    'def', 'defer', 'delete', 'do', 'elif', 'else', 'enum', 'export', 'extends', 'false', 'final',
    'finally', 'fn', 'for', 'from', 'func', 'function', 'go', 'if', 'impl', 'import', 'in',
    'interface', 'let', 'loop', 'match', 'mod', 'mut', 'new', 'None', 'null', 'nil', 'package',
    'private', 'pub', 'public', 'raise', 'ref', 'return', 'self', 'Self', 'static', 'struct',
    'super', 'switch', 'throw', 'trait', 'true', 'True', 'False', 'try', 'type', 'typeof',
    'unsafe', 'use', 'var', 'void', 'where', 'while', 'with', 'yield', 'SELECT', 'FROM', 'WHERE',
    'INSERT', 'INTO', 'VALUES', 'UPDATE', 'SET', 'DELETE', 'CREATE', 'TABLE', 'JOIN', 'ON',
  ]);

  function highlightCodeHtml(code, lang) {
    const src = String(code || '');
    const l = String(lang || '').trim().toLowerCase();
    const allowHashComment = ['py', 'python', 'sh', 'bash', 'zsh', 'shell', 'yaml', 'yml', 'toml', 'rb', 'ruby'].includes(l);
    const re = allowHashComment
      ? /(\/\/[^\n]*|\/\*[\s\S]*?\*\/|#[^\n]*)|("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'|`(?:\\[\s\S]|[^`\\])*`)|\b(0x[0-9a-fA-F_]+|\d[\d_]*(?:\.[\d_]+)?(?:[eE][+-]?\d+)?)\b|\b([A-Za-z_][A-Za-z0-9_]*)\b/g
      : /(\/\/[^\n]*|\/\*[\s\S]*?\*\/)|("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'|`(?:\\[\s\S]|[^`\\])*`)|\b(0x[0-9a-fA-F_]+|\d[\d_]*(?:\.[\d_]+)?(?:[eE][+-]?\d+)?)\b|\b([A-Za-z_][A-Za-z0-9_]*)\b/g;
    let out = '';
    let last = 0;
    let m;
    while ((m = re.exec(src)) !== null) {
      if (m.index > last) out += esc(src.slice(last, m.index));
      const tok = m[0];
      if (m[1]) {
        out += `<span class="tok-com">${esc(tok)}</span>`;
      } else if (m[2]) {
        const after = src.slice(re.lastIndex, re.lastIndex + 8);
        const cls = tok.startsWith('"') && /^\s*:/.test(after) ? 'tok-key' : 'tok-str';
        out += `<span class="${cls}">${esc(tok)}</span>`;
      } else if (m[3]) {
        out += `<span class="tok-num">${esc(tok)}</span>`;
      } else if (m[4]) {
        if (CODE_KEYWORDS.has(tok)) {
          out += `<span class="tok-kw">${esc(tok)}</span>`;
        } else if (/^[A-Z][A-Za-z0-9_]*$/.test(tok)) {
          out += `<span class="tok-type">${esc(tok)}</span>`;
        } else {
          out += esc(tok);
        }
      } else {
        out += esc(tok);
      }
      last = m.index + tok.length;
    }
    if (last < src.length) out += esc(src.slice(last));
    return out;
  }

  // XSS-safe rich markdown formatter (code blocks, headings, lists, blockquotes, tables, safe links)
  function formatMarkdown(raw) {
    try {
      let text = String(raw || '');
      const codeBlocks = [];
      text = text.replace(/```([a-zA-Z0-9_+-]*)[ \t]*\n([\s\S]*?)```/g, (_, lang, body) => {
        const idx = codeBlocks.length;
        const cid = `cb-${++codeBlockSeq}`;
        const cleanBody = body.replace(/\n$/, '');
        state.codeCopyRegistry[cid] = cleanBody;
        const langLabel = lang ? esc(lang) : 'code';
        codeBlocks.push(
          `<div class="code-block-wrap">`
          + `<div class="code-block-head"><span>${langLabel}</span><button type="button" class="code-copy-btn" data-copy-code="${cid}">Copy</button></div>`
          + `<pre class="code-box"><code>${highlightCodeHtml(cleanBody, lang)}</code></pre>`
          + `</div>`
        );
        return `\n\u0000CODE${idx}\u0000\n`;
      });

      const lines = text.split('\n');
      const out = [];
      let i = 0;
      const isTableSep = (ln) => /^\s*\|?(\s*:?-+:?\s*\|)+\s*:?-+:?\s*\|?\s*$/.test(ln);
      const parseCells = (ln) => ln.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map((c) => c.trim());

      while (i < lines.length) {
        const startI = i;
        const line = lines[i];
        const trimmed = line.trim();
        if (!trimmed) {
          i += 1;
          continue;
        }
        const codeMatch = trimmed.match(/^\u0000CODE(\d+)\u0000$/);
        if (codeMatch) {
          out.push(codeBlocks[Number(codeMatch[1])] || '');
          i += 1;
          continue;
        }
        if (/^([-*_]){3,}$/.test(trimmed)) {
          out.push('<hr>');
          i += 1;
          continue;
        }
        const headingMatch = trimmed.match(/^(#{1,4})\s+(.+)$/);
        if (headingMatch) {
          const lvl = headingMatch[1].length;
          out.push(`<h${lvl}>${renderInlineMarkdown(esc(headingMatch[2]))}</h${lvl}>`);
          i += 1;
          continue;
        }
        if (trimmed.startsWith('>')) {
          const qLines = [];
          while (i < lines.length && lines[i].trim().startsWith('>')) {
            qLines.push(renderInlineMarkdown(esc(lines[i].trim().replace(/^>\s?/, ''))));
            i += 1;
          }
          out.push(`<blockquote>${qLines.join('<br>')}</blockquote>`);
          continue;
        }
        if (trimmed.includes('|') && i + 1 < lines.length && isTableSep(lines[i + 1])) {
          const headers = parseCells(lines[i]);
          i += 2;
          const bodyRows = [];
          while (i < lines.length && lines[i].trim().includes('|') && lines[i].trim() !== '') {
            bodyRows.push(parseCells(lines[i]));
            i += 1;
          }
          const thHtml = headers.map((h) => `<th>${renderInlineMarkdown(esc(h))}</th>`).join('');
          const trHtml = bodyRows.map((r) => `<tr>${headers.map((_, ci) => `<td>${renderInlineMarkdown(esc(r[ci] || ''))}</td>`).join('')}</tr>`).join('');
          out.push(`<table><thead><tr>${thHtml}</tr></thead><tbody>${trHtml}</tbody></table>`);
          continue;
        }
        if (/^[-*+]\s+/.test(trimmed)) {
          const items = [];
          while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i])) {
            items.push(`<li>${renderInlineMarkdown(esc(lines[i].replace(/^\s*[-*+]\s+/, '')))}</li>`);
            i += 1;
          }
          out.push(`<ul>${items.join('')}</ul>`);
          continue;
        }
        if (/^\d+\.\s+/.test(trimmed)) {
          const items = [];
          while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
            items.push(`<li>${renderInlineMarkdown(esc(lines[i].replace(/^\s*\d+\.\s+/, '')))}</li>`);
            i += 1;
          }
          out.push(`<ol>${items.join('')}</ol>`);
          continue;
        }
        const pLines = [];
        while (i < lines.length) {
          const cur = lines[i];
          const curT = cur.trim();
          if (
            !curT
            || /^\u0000CODE\d+\u0000$/.test(curT)
            || /^#{1,4}\s+/.test(curT)
            || /^([-*_]){3,}$/.test(curT)
            || curT.startsWith('>')
            || /^[-*+]\s+/.test(curT)
            || /^\d+\.\s+/.test(curT)
          ) {
            break;
          }
          pLines.push(renderInlineMarkdown(esc(cur)));
          i += 1;
        }
        if (pLines.length > 0) {
          out.push(`<p>${pLines.join('<br>')}</p>`);
        }
        if (i === startI) {
          out.push(`<p>${renderInlineMarkdown(esc(lines[i]))}</p>`);
          i += 1;
        }
      }
      let rendered = out.join('');
      rendered = rendered.replace(/\u0000CODE(\d+)\u0000/g, (_, idx) => codeBlocks[Number(idx)] || '');
      return `<div class="md-body">${rendered}</div>`;
    } catch (err) {
      logConsole('error', 'ui', 'Markdown render fallback', String(err));
      return `<div class="md-body"><pre class="code-box">${esc(raw)}</pre></div>`;
    }
  }

  function stripBotTargetPrefix(prompt) {
    const s = String(prompt || '');
    const m = s.match(/^\[Target Project:[^\]]+\]\n\n([\s\S]*)$/);
    return m ? m[1] : s;
  }

  function formatEventClock(ts) {
    if (!ts) return '';
    try {
      const d = new Date(ts);
      if (Number.isNaN(d.getTime())) return '';
      return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    } catch (_) {
      return '';
    }
  }

  function renderDiffHtml(diffText) {
    if (!diffText) return '';
    const lines = String(diffText).split('\n').map((line) => {
      let cls = 'diff-line';
      if (line.startsWith('+') && !line.startsWith('+++')) cls += ' diff-add';
      else if (line.startsWith('-') && !line.startsWith('---')) cls += ' diff-del';
      else if (line.startsWith('@@')) cls += ' diff-hunk';
      return `<div class="${cls}">${esc(line)}</div>`;
    }).join('');
    return `<div class="diff-box">${lines}</div>`;
  }

  // A refused turn never ran. Show its prompt, or say it was withheld, with the reason.
  function refusedPromptText(kind) {
    const r = kind.refused || {};
    const text = r.prompt_withheld ? '(prompt withheld)' : (kind.user_prompt || '');
    return `[Refused: ${r.reason || 'not run'}] ${text}`.trim();
  }

  function buildChatTurns(events) {
    const turns = [];
    let current = null;
    const toolMap = {};

    for (const ev of events || []) {
      const k = ev.kind || {};
      if (k.type === 'turn_started') {
        current = {
          kind: 'turn',
          turn_id: k.turn_id,
          start_seq: ev.seq,
          end_seq: ev.seq,
          timestamp: ev.timestamp || null,
          user_prompt: k.refused ? refusedPromptText(k) : (k.user_prompt || ''),
          refused: k.refused || null,
          images: Array.isArray(k.images) ? k.images : [],
          thinking: '',
          assistant_text: '',
          tools: [],
          usage: { input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0 },
          cost_usd: 0,
          finish_reason: null,
        };
        turns.push(current);
      } else if (k.type === 'subagent_started' && current) {
        (current.workers ||= []).push(k);
      } else if (k.type === 'model_input' && k.source === 'queued_user_message' && current) {
        // A message typed while the turn ran, read between tool calls.
        const text = queuedReadText(k);
        if (text) (current.queued_reads ||= []).push(text);
      } else if (k.type === 'tool_call_requested' && k.call) {
        const rec = { id: k.call.id, name: k.call.name, args: k.call.arguments, done: false, output: null };
        toolMap[k.call.id] = rec;
        if (current) {
          current.tools.push(rec);
          current.end_seq = ev.seq;
        }
      } else if (k.type === 'tool_call_completed') {
        const rec = toolMap[k.call_id] || { id: k.call_id, name: k.tool_name, args: null, done: true, output: null };
        rec.done = true;
        rec.output = k.output;
        rec.duration_ms = k.duration_ms;
        if (current) {
          if (!toolMap[k.call_id]) current.tools.push(rec);
          current.end_seq = ev.seq;
        }
      } else if (k.type === 'assistant_message' && k.message) {
        const blocks = k.message.content || [];
        let think = '';
        let txt = '';
        for (const b of blocks) {
          if (b.type === 'thinking' && b.thinking) think += b.thinking;
          if (b.type === 'text' && b.text) txt += b.text;
        }
        if (current) {
          if (think) current.thinking += (current.thinking ? '\n' : '') + think;
          if (txt) current.assistant_text += (current.assistant_text ? '\n' : '') + txt;
          current.end_seq = ev.seq;
        }
      } else if (k.type === 'budget_recorded' && current) {
        if (k.usage) {
          current.usage.input_tokens += Number(k.usage.input_tokens || 0);
          current.usage.output_tokens += Number(k.usage.output_tokens || 0);
          current.usage.cache_read_tokens += Number(k.usage.cache_read_tokens || 0);
          current.usage.cache_write_tokens += Number(k.usage.cache_write_tokens || 0);
        }
        current.cost_usd += Number(k.cost_usd || 0);
        current.end_seq = ev.seq;
      } else if (k.type === 'usage_unavailable' && current) {
        current.usageIncomplete = true;
      } else if (k.type === 'file_rewound') {
        turns.push({
          kind: 'notice',
          title: `Rewound ${k.path}`,
          body: k.restored_hash ? 'Restored the saved version' : 'Removed the file the chat had created',
        });
      } else if (k.type === 'context_compacted') {
        turns.push({
          kind: 'notice',
          title: `History compacted (through #${k.through_seq})`,
          body: k.summary ? String(k.summary).slice(0, 220) : 'Older messages were folded into a summary.',
        });
      } else if (k.type === 'session_forked') {
        turns.push({
          kind: 'notice',
          title: `Branched from #${k.from_seq}`,
          body: 'This chat continues from an earlier point, in a new chat.',
        });
      } else if (k.type === 'provider_notice') {
        turns.push({ kind: 'notice', title: 'Note', body: k.message || '' });
      } else if (k.type === 'error_occurred') {
        const problem = explainProblem(k.message || 'Unknown error');
        turns.push({ kind: 'notice', title: 'Error', body: problem.text, isError: true, actions: problem.actions });
      } else if (k.type === 'turn_completed' && current) {
        current.finish_reason = k.finish_reason;
        current.end_seq = ev.seq;
        if (ev.timestamp) current.timestamp = ev.timestamp;
      }
    }
    return turns;
  }

  function chatHistory() {
    return state.eventsBySession[sessionKey(state.activeProjectId, activeSessionId())] || [];
  }

  function chatDialog(title, className) {
    const dialog = document.createElement('dialog');
    dialog.className = 'chat-dialog ' + className;
    dialog.setAttribute('aria-label', title);
    dialog.innerHTML = `<header class="section-head"><strong>${esc(title)}</strong>
      <button type="button" class="btn" data-close>Close</button></header><section></section>`;
    dialog.querySelector('[data-close]').onclick = () => dialog.close();
    dialog.addEventListener('close', () => dialog.remove(), { once: true });
    document.body.append(dialog);
    dialog.showModal();
    return dialog;
  }

  function promptPicker(events, label) {
    const box = document.createElement('div');
    box.className = 'prompt-picker';
    box.innerHTML = `<input class="input" type="search" placeholder="Find a prompt…" aria-label="Find a prompt">
      <select size="6" aria-label="${esc(label)}"></select><div class="muted"></div>`;
    const select = box.querySelector('select');
    const input = box.querySelector('input');
    const preview = box.querySelector('.muted');
    const describe = ev => ev.kind.refused ? refusedPromptText(ev.kind) : (ev.kind.user_prompt || 'Image prompt');
    select.onchange = () => {
      const ev = events.find(e => String(e.seq) === select.value);
      preview.textContent = ev ? describe(ev) : 'No matching prompts';
    };
    input.oninput = () => {
      select.replaceChildren();
      events.forEach((ev, i) => {
        if (describe(ev).toLowerCase().includes(input.value.trim().toLowerCase())) {
          select.add(new Option(`You · ${events.length - i}   ${describe(ev)}`, String(ev.seq)));
        }
      });
      select.selectedIndex = select.options.length ? 0 : -1;
      select.onchange();
    };
    input.oninput();
    return box;
  }

  let promptCursor = {};
  function jumpPrompt(direction, target) {
    const key = sessionKey(state.activeProjectId, activeSessionId());
    const prompts = chatHistory().filter(e => e.kind.type === 'turn_started');
    if (!prompts.length) return showToast('No prompts in this chat yet.');
    const index = prompts.findIndex(e => key === promptCursor.key && e.seq === promptCursor.seq);
    const seq = target ?? prompts[((index < 0 && direction < 0 ? 0 : index) + direction + prompts.length) % prompts.length].seq;
    if (state.chatSearchOpen && state.chatSearchQuery) {
      state.chatSearchQuery = '';
      document.getElementById('chat-search-input').value = '';
      renderChatMessages();
    }
    const node = document.querySelector(`#chat-messages [data-prompt-seq="${Number(seq)}"]`);
    if (!node) return;
    promptCursor = { key, seq };
    document.querySelector('.prompt-current')?.classList.remove('prompt-current');
    node.classList.add('prompt-current');
    node.scrollIntoView({ block: 'start' });
  }

  function browsePrompts() {
    if (state.view !== 'chat') {
      state.view = 'chat';
      state.activeBotSlug = null;
      updateChrome();
      renderView();
    }
    const events = chatHistory().filter(e => e.kind.type === 'turn_started').reverse();
    if (!events.length) return showToast('No prompts in this chat yet.');
    const key = sessionKey(state.activeProjectId, activeSessionId());
    const dialog = chatDialog('Your prompts', 'chat-prompts');
    const picker = promptPicker(events, 'Jump to prompt');
    dialog.querySelector('section').append(picker);
    const select = picker.querySelector('select');
    const jump = document.createElement('button');
    jump.className = 'btn btn-primary';
    jump.textContent = 'Jump to prompt';
    picker.append(jump);
    jump.onclick = select.ondblclick = () => {
      if (!select.value) return;
      dialog.close();
      if (key === sessionKey(state.activeProjectId, activeSessionId())) jumpPrompt(0, Number(select.value));
    };
    picker.onkeydown = e => {
      if (e.key === 'Enter') { e.preventDefault(); jump.click(); }
      if (e.target.tagName === 'INPUT' && e.key === 'ArrowDown') { e.preventDefault(); select.focus(); }
    };
    picker.querySelector('input').focus();
  }

  function copyReply() {
    const reply = buildChatTurns(chatHistory()).reverse().find(t => t.finish_reason && t.assistant_text);
    return reply ? copyToClipboard(reply.assistant_text) : showToast('No completed reply yet.');
  }

  // Keep graph history scoped to this session. Treat all diagram text as inert data.
  function graphPages(events, slot) {
    const pages = [], plans = new Map(), seen = new Set();
    let team, prompt = '';
    function blocks(text) {
      for (const m of (text || '').matchAll(/^\s*```mermaid\s*\n([\s\S]*?)^\s*```\s*$/gim)) {
        if (m[1].trim()) pages.push({ title: 'Conversation diagram', source: m[1].trim() });
      }
    }
    function worker(k) {
      if (!team) {
        team = { title: prompt || 'Chat workers', workers: [] };
        pages.push(team);
      }
      team.workers.push(k);
      seen.add(k.child_session_id);
    }
    function plan(id, title, nodes) {
      if (!plans.has(id)) {
        const page = { title: title || 'Task graph', nodes: [] };
        pages.push(page);
        plans.set(id, page);
      }
      const page = plans.get(id);
      if (Array.isArray(nodes)) page.nodes = nodes.filter(n => n?.id).map(n => ({ ...n }));
      return page;
    }
    for (const { kind: k } of events) {
      switch (k.type) {
        case 'turn_started': team = null; prompt = k.user_prompt; blocks(prompt); break;
        case 'assistant_message':
          blocks((k.message?.content || []).filter(b => b.type === 'text').map(b => b.text).join('\n'));
          break;
        case 'subagent_started': worker(k); break;
        case 'subagent_completed':
          if (!seen.has(k.child_session_id)) worker({ ...k, role: k.agent_name, task: 'Completed' });
          blocks(k.summary);
          break;
        case 'swarm_graph_started': plan(k.dag_id, k.title, k.nodes); break;
        case 'swarm_node_updated': {
          const page = plan(k.dag_id);
          const node = page.nodes.find(n => n.id === k.node_id);
          if (node) node.status = k.status;
          else page.nodes.push({ id: k.node_id, title: k.role, status: k.status });
          break;
        }
      }
    }
    if (slot?.running) {
      if (slot.prompt !== prompt) { team = null; prompt = slot.prompt; }
      for (const w of slot.workers || []) if (!seen.has(w.child_session_id)) worker(w);
    }
    return pages;
  }

  // The live team: who runs what, which files several sessions wrote, who told whom.
  function teamHtml(team) {
    const ago = at => {
      const s = Math.max(0, Math.round((Date.now() - Date.parse(at)) / 1000));
      return s < 90 ? `${s} s` : s < 5400 ? `${Math.round(s / 60)} min` : `${Math.round(s / 3600)} h`;
    };
    const glyph = { running: '▶', idle: '·', archived: '✓' };
    const members = team.members.map(m => {
      const body = `<strong>${glyph[m.state] || '·'} ${esc(m.class || 'chat')} · ${esc(m.title)}</strong>
        <span class="muted">${esc([m.state, m.active_tool, m.files_total ? `${m.files_total} file${m.files_total === 1 ? '' : 's'}` : '', m.unread ? `${m.unread} unread` : ''].filter(Boolean).join(' · '))}</span>`;
      return m.session_id === team.root
        ? `<div class="graph-task">${body}</div>`
        : `<button class="btn graph-task" data-worker-activity="${esc(m.session_id)}" data-project-id="${esc(state.activeProjectId)}">${body}View activity ↗</button>`;
    }).join('');
    const shared = team.files.filter(f => f.writers.length > 1).map(f =>
      `<div class="graph-task"><strong>⚠ ${esc(f.path)}</strong><span class="muted">${f.writers.map(w => `${esc(w.title)} ${ago(w.at)}`).join(' · ')}</span></div>`).join('');
    const messages = team.messages.slice(-8).map(m =>
      `<div class="graph-task"><strong>${esc(m.from_title)} → ${esc(m.to_title)}</strong><span class="muted">${esc(m.kind)} · ${esc(m.preview)} ${m.delivered ? '✓ read' : '… waiting'}</span></div>`).join('');
    const running = team.members.filter(m => m.state === 'running').length;
    return `<p class="muted">${team.members.length} sessions · ${running} running</p>${members}
      ${shared ? `<h4>Files written by several sessions</h4>${shared}` : ''}
      ${messages ? `<h4>Messages</h4>${messages}` : ''}`;
  }

  function graphContent(page, board) {
    if (page.team) return { source: page.source, html: teamHtml(page.team) };
    if (page.source) return {
      source: page.source,
      html: `<pre class="code-box">${esc(page.source.replace(/-->|->>/g, '──▶').replace(/==>/g, '══▶'))}</pre>`,
    };
    const nodes = page.workers ? [{ id: 'root', title: 'Orchestrator' }, ...page.workers.map((w,i) => {
      const item = board.find(b => b.session.id === w.child_session_id);
      return { id: String(i), title: w.task, role: w.role, status: [item?.state, item?.active_tool].filter(Boolean).join(' · '), depends_on: ['root'], worker: w, model: item?.session.model };
    })] : page.nodes;
    const lines = ['flowchart TD'];
    const entries = nodes.map((node, i) => {
      const title = node.title || node.role || `Task ${i+1}`;
      const label = [title, node.status].filter(Boolean).join(' · ');
      lines.push(`  n${i}["${label.replace(/["<>&#\r\n]/g, ' ')}"]`);
      const parents = [];
      for (const dep of Array.isArray(node.depends_on) ? node.depends_on : []) {
        const j = nodes.findIndex(n => n.id === dep);
        if (j < 0) continue;
        lines.push(`  n${j} --> n${i}`);
        parents.push(nodes[j].title);
      }
      const meta = [node.role, node.status, node.model].filter(Boolean).join(' · ');
      const body = `${parents.length ? `<small>${esc(parents.join(' + '))} →</small>` : ''}
        <strong>${esc(title)}</strong><span class="muted">${esc(meta)}</span>`;
      return node.worker
        ? `<button class="btn graph-task" data-worker-activity="${esc(node.worker.child_session_id)}" data-project-id="${esc(state.activeProjectId)}">${body}View activity ↗</button>`
        : `<div class="graph-task">${body}</div>`;
    });
    return { source: lines.join('\n'), html: entries.join('') };
  }

  function showSwarm(workersOnly) {
    const pid = state.activeProjectId, sid = activeSessionId();
    if (!sid) return showToast('Open a chat first.');
    const key = sessionKey(pid, sid);
    const dialog = chatDialog(workersOnly ? 'Workers' : 'Diagrams', 'chat-swarm');
    const section = dialog.querySelector('section');
    section.innerHTML = `<div class="row-gap">
      <button class="btn" data-mode></button><button class="btn" data-manual>Manual…</button>
      <span class="muted">Up to ${esc(activeSnapshot()?.worker_limit)} parallel workers</span></div>
      <div class="row-gap" data-controls>
        <button class="btn" data-prev aria-label="Previous diagram">←</button>
        <span data-count></span><button class="btn" data-next aria-label="Next diagram">→</button>
        <button class="btn" data-source>Source</button><button class="btn" data-copy>Copy</button>
        <button class="btn" data-download>Download</button>
      </div><div class="graph-scroll" tabindex="0"></div>`;
    const get = sel => section.querySelector(sel);
    const body = get('.graph-scroll');
    let index = null, source = false, count = 0, code = '', board = activeSnapshot()?.session_board || [], team = null, teamSource = '';
    let events = chatHistory();
    const current = () => pid === state.activeProjectId && sid === activeSessionId() && dialog.open;
    function draw() {
      const pages = graphPages(events, state.streamingBySession[key]);
      const live = team?.members?.length > 1;
      if (live) pages.push({ title: 'Team', team, source: teamSource });
      const teams = live ? pages.slice(-1) : pages.filter(p => p.workers);
      count = pages.length;
      index = Math.max(0, Math.min(index ?? count - 1, count - 1));
      get('[data-mode]').textContent = workersOnly ? 'Diagrams' : 'Workers';
      get('[data-controls]').hidden = workersOnly || !count;
      get('[data-count]').textContent = `${index+1} / ${count}`;
      get('[data-prev]').disabled = get('[data-next]').disabled = count < 2;
      get('[data-source]').textContent = source ? 'Graph' : 'Source';
      const visible = workersOnly ? teams.reverse() : pages.slice(index, index + 1);
      const html = visible.map(p => {
        const content = graphContent(p, board);
        code = content.source;
        return `<h3>${esc(p.title)}</h3>${!workersOnly && source ? `<pre class="code-box">${esc(code)}</pre>` : content.html}`;
      }).join('') || (workersOnly
        ? '<p>The orchestrator starts workers for independent tasks. Their assignments and activity will appear here.</p>'
        : '<p>This chat has no worker graphs, task plans or diagrams yet.</p>');
      if (body.innerHTML !== html) {
        const focused = body.querySelector(':focus')?.dataset.workerActivity;
        body.innerHTML = html;
        if (focused) [...body.querySelectorAll('[data-worker-activity]')]
          .find(button => button.dataset.workerActivity === focused)?.focus({preventScroll:true});
      }
    }
    function cycle(delta) {
      if (workersOnly || !count) return;
      index = (index + count + delta) % count;
      draw();
      body.scrollTop = 0;
    }
    get('[data-mode]').onclick = () => { workersOnly = !workersOnly; draw(); body.scrollTop = 0; };
    get('[data-prev]').onclick = () => cycle(-1);
    get('[data-next]').onclick = () => cycle(1);
    get('[data-source]').onclick = () => { source = !source; draw(); body.scrollTop = 0; };
    get('[data-copy]').onclick = e => copyToClipboard(code, e.currentTarget);
    get('[data-download]').onclick = () => download(new Blob([code], { type: 'text/plain' }), `diagram-${index+1}.mmd`);
    body.onclick = e => {
      const button = e.target.closest('[data-worker-activity]');
      if (button) inspectWorker(button);
    };
    dialog.onkeydown = e => {
      if (['ArrowRight','ArrowLeft','ArrowUp','ArrowDown'].includes(e.key)) {
        e.preventDefault();
        if (e.key === 'ArrowUp' || e.key === 'ArrowDown') body.scrollTop += e.key === 'ArrowUp' ? -60 : 60;
        else cycle(e.key === 'ArrowRight' ? 1 : -1);
      }
    };
    get('[data-manual]').onclick = async () => {
      const goal = (document.getElementById('chat-input')?.value || state.draftsByContext[key] || '').trim();
      if (!current()) return;
      dialog.close();
      if (!goal) return showToast('Enter a goal in the chat draft first.');
      if (activeStreamInfo()?.running) return showToast('Wait for the current turn to finish.');
      const ok = await openConfirmDialog({
        title: 'Run a manual workflow',
        message: 'Run a separate four-task workflow in this workspace? Inspect the goal first. Map code and audit policy in parallel, then verify the findings.\n\n' + goal,
        confirmLabel: 'Run draft',
      });
      if (!ok || pid !== state.activeProjectId || sid !== activeSessionId()) return;
      try {
        await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/swarm`, pid), {
          method: 'POST', body: JSON.stringify({goal}),
        }, false);
        await refreshSnapshot(false, pid);
        if (pid === state.activeProjectId && sid === activeSessionId()) showSwarm(false);
      } catch (err) { showToast(err.message, true); }
    };
    draw();
    // Refresh just this session's graph when a worker changes state.
    let timer, revision = 0;
    const refresh = async () => {
      if (!current()) return;
      const request = ++revision;
      try {
        const result = await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/swarm`, pid), {}, false);
        if (!current() || request !== revision) return;
        events = result.events;
        board = result.workers;
        team = result.team;
        teamSource = result.team_mermaid || '';
        draw();
      } catch (err) { if (current()) showToast(err.message, true); }
    };
    const update = e => {
      if (e.detail.pid !== pid || timer) return;
      if (e.detail.sid !== sid && !board.some(w => w.session.id === e.detail.sid)) return;
      timer = setTimeout(() => { timer = null; refresh(); }, 250);
    };
    document.addEventListener('swarm-update', update);
    dialog.addEventListener('close', () => {
      clearTimeout(timer);
      document.removeEventListener('swarm-update', update);
    });
    refresh();
  }

  function workerLinks(workers, mode) {
    const pid = mode === 'bot' ? '__bots__' : state.activeProjectId;
    return (workers || []).map(w => `<div><button type="button" class="btn btn-xs"
      data-worker-activity="${esc(w.child_session_id)}" data-project-id="${esc(pid)}">
      View worker ↗ · ${esc(w.role)} · ${esc(w.task)}</button>
      ${mode === 'chat' ? '<button type="button" class="btn btn-xs" data-project-command="/swarm">View in Swarm</button>' : ''}</div>`).join('');
  }

  async function inspectWorker(button) {
    const { workerActivity: sid, projectId: pid } = button.dataset;
    const title = button.querySelector('strong')?.textContent || button.textContent.trim().replace('View worker ↗ · ', '');
    const dialog = chatDialog('Worker · ' + title, 'worker-activity');
    const body = dialog.querySelector('section');
    body.textContent = 'Loading…';
    let lastSeq = -1;
    while (dialog.open) {
      try {
        const { events } = await fetchSessionEvents(sid, pid);
        const seq = events.at(-1)?.seq || 0;
        if (seq !== lastSeq) {
          lastSeq = seq;
          const turns = buildChatTurns(events);
          const approvals = events.filter(ev => ev.kind.type === 'approval_requested').map(({kind}) => {
            const resolution = events.find(ev => ev.kind.type === 'approval_resolved' && ev.kind.call_id === kind.call_id);
            const decision = resolution?.kind.decision || 'pending';
            return `<p>Approval · ${esc(kind.tool_name)} · ${esc(typeof decision === 'string' ? decision : Object.keys(decision).join(' '))}<br>${esc(kind.reason)}</p>`;
          }).join('');
          const open = new Set([...body.querySelectorAll('details')].flatMap((el,i) => el.open ? [i] : []));
          body.innerHTML = approvals + turns.map(t => t.kind === 'notice' ? esc(t.body) :
            `<h3>${esc(t.user_prompt)}</h3>` +
            renderToolCards(t.tools) +
            `<pre class="code-box">${esc(t.assistant_text || '')}</pre><div class="muted">${esc(finishReasonLabel(t.finish_reason))}</div>`
          ).join('') || 'Waiting for activity…';
          body.querySelectorAll('details').forEach((el,i) => { if (open.has(i)) el.open = true; });
          if (turns.filter(t => t.kind === 'turn').at(-1)?.finish_reason) break;
        }
      } catch (err) {
        body.textContent = String(err);
        break;
      }
      await new Promise(resolve => setTimeout(resolve, 1200));
    }
  }

  async function recentChats(pid) {
    return apiFetch(withProject('/api/chat-history', pid), {}, false);
  }

  async function seedRecall(pid, sid, events) {
    const key = sessionKey(pid, sid);
    if (state.promptHistoryByContext[key]?.length) return;
    let prompts = events.filter(ev => ev.kind.type === 'turn_started').map(ev => ev.kind.user_prompt).filter(Boolean);
    if (!prompts.length) {
      try { prompts = (await recentChats(pid)).prompts; }
      catch (err) { logConsole('warn','history',String(err)); return; }
    }
    if (!state.promptHistoryByContext[key]?.length) state.promptHistoryByContext[key] = prompts.slice(-100);
  }

  async function resumeChat() {
    const pid = state.activeProjectId;
    const { chats } = await recentChats(pid);
    if (pid !== state.activeProjectId) return;
    const previous = chats.filter(chat => chat.id !== activeSessionId());
    if (!previous.length) return showToast('No other saved chats in this workspace.');
    const dialog = chatDialog('Resume a chat', 'resume-chat');
    const section = dialog.querySelector('section');
    section.innerHTML = '<input type="search" class="input" aria-label="Find a chat" placeholder="Find a chat…"><div class="graph-scroll"></div>';
    const input = section.querySelector('input');
    const list = section.querySelector('.graph-scroll');
    input.oninput = () => {
      list.replaceChildren();
      for (const chat of previous) {
        if (!chat.title.toLowerCase().includes(input.value.trim().toLowerCase())) continue;
        const button = document.createElement('button');
        button.className = 'btn graph-task';
        button.innerHTML = `<strong>${esc(chat.title)}</strong><small>${esc(new Date(chat.updated_at).toLocaleString())}${chat.archived_at ? ' · archived' : ''}</small>`;
        button.onclick = async () => {
          if (pid !== state.activeProjectId) return;
          dialog.close();
          try {
            if (chat.archived_at) {
              await apiFetch(withProject(`/api/sessions/${encodeURIComponent(chat.id)}/archive`,pid),
                {method:'POST',body:JSON.stringify({archived:false})},false);
              chat.archived_at = null;
            }
            if (pid !== state.activeProjectId) return;
            const sessions = activeSnapshot().sessions;
            if (!sessions.some(row => row.id === chat.id)) sessions.push(chat);
            state.chatSearchOpen = false;
            state.chatSearchQuery = '';
            state.editingTurn = null;
            await selectSession(chat.id);
          } catch (err) { showToast(err.message,true); }
        };
        list.append(button);
      }
      if (!list.children.length) list.textContent = 'No matching chats';
    };
    input.oninput();
    input.onkeydown = e => { if (e.key === 'Enter') list.querySelector('button')?.click(); };
    input.focus();
  }

  function toolRequest(t) {
    return JSON.stringify({name:t.name,arguments:t.args},null,2);
  }

  function toolTranscript(t) {
    return toolRequest(t) + (t.output ? `\n\nOutput [${t.output.is_error ? 'err' : 'ok'}, ${t.duration_ms ?? 0}ms]\n${t.output.content}` : '');
  }

  function renderToolCards(tools) {
    const cards = [];
    for (const t of tools) {
      const prior = cards.at(-1);
      if (prior && ['session_read','session_status'].includes(t.name) && t.done && prior.done &&
          t.output && !t.output.is_error && !t.output.diff && !prior.output?.is_error &&
          prior.output?.content === t.output.content && toolRequest(prior) === toolRequest(t)) {
        cards[cards.length-1] = {...t, repeats: (prior.repeats || 1)+1};
      } else cards.push(t);
    }
    return cards.map(renderToolCardHtml).join('');
  }

  document.addEventListener('click', e => {
    const btn = e.target.closest('[data-outcome-action]');
    if (btn) runOutcomeAction(btn.dataset.outcomeAction);
  });

  document.addEventListener('click', e => {
    const btn = e.target.closest('[data-copy-tool]');
    if (!btn) return;
    const card = btn.closest('.tool-card');
    const request = card.querySelector('.tool-request').textContent;
    const outputEl = card.querySelector('.tool-output');
    const output = toolOutputRegistry.get(outputEl?.dataset.toolOutId) ?? (outputEl?.textContent || '');
    const payload = {call:request, output, all:request + '\n\n' + card.dataset.outputLabel + '\n' + output};
    copyToClipboard(payload[btn.dataset.copyTool],btn);
  });

  // Tool output can be megabytes. Render a preview and let the user reveal the rest in steps.
  const TOOL_OUTPUT_PREVIEW_CHARS = 6000;
  const TOOL_OUTPUT_MORE_CHARS = 24000;
  const TOOL_OUTPUT_REGISTRY_MAX = 300;
  const toolOutputRegistry = new Map();
  let toolOutputSeq = 0;
  function registerToolOutput(content) {
    toolOutputSeq += 1;
    const id = 'to' + toolOutputSeq;
    toolOutputRegistry.set(id, content);
    if (toolOutputRegistry.size > TOOL_OUTPUT_REGISTRY_MAX) {
      toolOutputRegistry.delete(toolOutputRegistry.keys().next().value);
    }
    return id;
  }
  function renderToolOutputHtml(content) {
    const text = String(content);
    if (text.length <= TOOL_OUTPUT_PREVIEW_CHARS) {
      return `<pre class="code-box tool-output">${esc(text)}</pre>`;
    }
    const id = registerToolOutput(text);
    return `<pre class="code-box tool-output" data-tool-out-id="${id}" data-shown="${TOOL_OUTPUT_PREVIEW_CHARS}">${esc(text.slice(0, TOOL_OUTPUT_PREVIEW_CHARS))}</pre>
      <div class="row-gap tool-output-more"><span class="muted mono">Showing ${TOOL_OUTPUT_PREVIEW_CHARS.toLocaleString()} of ${text.length.toLocaleString()} characters</span>
      <button type="button" class="btn btn-xs" data-tool-more="${id}">Show more</button></div>`;
  }
  document.addEventListener('click', e => {
    const btn = e.target.closest('[data-tool-more]');
    if (!btn) return;
    const card = btn.closest('.tool-card');
    const pre = card && card.querySelector('.tool-output');
    const full = toolOutputRegistry.get(btn.dataset.toolMore);
    if (!pre || full === undefined) return;
    const shown = Math.min(full.length, Number(pre.dataset.shown || 0) + TOOL_OUTPUT_MORE_CHARS);
    pre.textContent = full.slice(0, shown);
    pre.dataset.shown = String(shown);
    const note = btn.parentElement.querySelector('span');
    if (shown >= full.length) {
      btn.parentElement.remove();
    } else if (note) {
      note.textContent = `Showing ${shown.toLocaleString()} of ${full.length.toLocaleString()} characters`;
    }
  });

  function renderToolCardHtml(t) {
    const out = t.output;
    const isErr = Boolean(out && out.is_error);
    const badgeCls = !t.done ? 'tag-accent' : (isErr ? 'tag-danger' : 'tag-ok');
    const wasDenied = isErr && /operator denied tool execution|policy denied/i.test(String(out.content || ''));
    const badgeTxt = !t.done ? 'running…' : (wasDenied ? 'denied' : (isErr ? 'error' : `ok ${t.duration_ms ?? 0}ms`));
    const deniedHint = wasDenied
      ? `<div class="msg-system tool-denied">This call was not allowed, and the model was told. It can try another way. To allow this kind of call, approve it when asked, or change the policy mode (Ask, Plan or Auto).
          <div class="row-gap" style="margin-top:4px;">${outcomeButtonsHtml(['policy'])}</div></div>`
      : '';
    const targetPreview = t.args && (t.args.path || t.args.command || t.args.query || t.args.op)
      ? String(t.args.path || t.args.command || t.args.query || t.args.op)
      : '';
    const diffHtml = out && out.diff ? renderDiffHtml(out.diff) : '';
    const outPreview = out && out.content ? renderToolOutputHtml(out.content) : '';
    return `<details class="tool-card" data-output-label="Output [${isErr ? 'err' : 'ok'}, ${esc(t.duration_ms ?? 0)}ms]"${out && out.diff ? ' open' : ''}>
      <summary>
        <span><span class="tag">${esc(t.name)}</span> <span class="mono muted">${esc(targetPreview)}</span></span>
        <span class="tag ${badgeCls}">${t.repeats ? '×'+t.repeats+' · last ' : ''}${esc(badgeTxt)}</span>
      </summary>
      <div class="row-gap">
        <button type="button" class="btn btn-xs" data-copy-tool="call">Copy call</button>
        ${out ? '<button type="button" class="btn btn-xs" data-copy-tool="output">Copy output</button><button type="button" class="btn btn-xs" data-copy-tool="all">Copy both</button>' : ''}
      </div>
      <pre class="code-box tool-request">${esc(toolRequest(t))}</pre>
      ${diffHtml}
      ${outPreview}
      ${deniedHint}
    </details>`;
  }

  function renderDiffLinesHtml(patchText) {
    if (!patchText) return '<div class="muted" style="font-size:12px;">No diff available.</div>';
    const lines = String(patchText).split('\n').slice(0, 350).map((ln) => {
      let cls = '';
      if (ln.startsWith('+') && !ln.startsWith('+++')) cls = 'diff-line-add';
      else if (ln.startsWith('-') && !ln.startsWith('---')) cls = 'diff-line-del';
      else if (ln.startsWith('@@') || ln.startsWith('diff --git')) cls = 'diff-line-hunk';
      return cls ? `<span class="${cls}">${esc(ln)}</span>` : esc(ln);
    }).join('\n');
    return `<pre class="diff-box">${lines}</pre>`;
  }

  function renderAttentionView(main) {
    const att = state.attentionData || {
      total_count: 0, approvals: [], in_review_tasks: [], failed_tasks: [], unread_signals: [], pending_cards: [],
    };
    if (att.total_count === 0) {
      main.innerHTML = `<div class="view-scroll"><div class="empty-dashboard" style="padding:48px 16px;">
        <div style="font-size:32px;">★</div>
        <h2>Nothing needs you</h2>
        <p class="muted" style="max-width:440px;">No approvals, reviews, failed runs, or escalations need human judgment. Your bots and workers are running smoothly.</p>
        <div class="row-gap">
          <button type="button" class="btn btn-primary" data-select-bot="lead">Go to the @lead bot</button>
          <button type="button" class="btn" data-open-board="1">Open the board</button>
        </div>
      </div></div>`;
      return;
    }

    const apHtml = sortApprovalsFifo(att.approvals || []).map((a) => {
      if (a.question) return renderQuestionCardHtml(a);
      const trustBtn = a.repo_trusted === false && a.project_id && a.project_id !== '__bots__'
        ? `<button type="button" class="btn btn-xs" data-trust-project="${esc(a.project_id)}" data-trust-name="${esc(a.project_name || a.project_id)}" title="Trust this workspace to enable scripts, LSP, MCP, Auto mode and detected cache writes">🔓 Trust ${esc(a.project_name || 'workspace')}</button>`
        : '';
      return `<div class="card card-urgent">
      <div class="panel-header">
        <div><span class="tag tag-warn">APPROVAL (${esc(a.risk)})</span> <strong>${esc(a.tool_name)}</strong> <span class="badge mono">${esc(a.project_name || a.project_id)}</span></div>
      </div>
      ${a.project_path ? `<div class="mono muted" style="font-size:11px;">📁 ${esc(a.project_path)}</div>` : ''}
      ${renderApprovalBodyHtml(a)}
      <div class="row-gap" style="flex-wrap:wrap;">
        ${approvalAllowButtons(a, a.project_id, 'xs')}
        <button type="button" class="btn btn-xs btn-danger" data-approve-call="${esc(a.call_id)}" data-decision="deny" data-approve-project="${esc(a.project_id)}">Deny</button>
         <button type="button" class="btn btn-xs btn-danger" data-approve-call="${esc(a.call_id)}" data-decision="deny" data-deny-reason="1" data-approve-project="${esc(a.project_id)}" title="Deny, and tell the model why">Deny with reason…</button>
        ${trustBtn}
      </div>
    </div>`;
    }).join('');

    const revHtml = (att.in_review_tasks || []).map((t) => {
      const fullPatch = state.expandedAttentionDiffs[t.id];
      const shownDiff = fullPatch !== undefined ? fullPatch : (t.diff_preview || '');
      const reviewTag = t.reviewer_bot ? `<span class="tag tag-warn">Reviewer: @${esc(t.reviewer_bot)}</span>` : '';
      const patchTag = t.patch_blob_hash ? `<span class="tag tag-ok">Worktree Patch Ready</span>` : '';
      return `<div class="card card-action">
        <div class="panel-header">
          <div class="row-gap">
            <span class="tag tag-warn">IN REVIEW</span>
            <strong>${esc(t.title)}</strong>
            <span class="badge mono">${esc(t.id)}</span>
            <span class="tag tag-accent">@${esc(t.owner_bot)}</span>
            ${reviewTag}${patchTag}
          </div>
          <div class="row-gap">
            ${t.patch_blob_hash && fullPatch === undefined ? `<button type="button" class="btn btn-xs" data-load-att-diff="${esc(t.id)}">Inspect Full Diff</button>` : ''}
            ${t.worker_session_id ? `<button type="button" class="btn btn-xs" data-live-worker-task="${esc(t.id)}">👁 Live Worker</button>` : ''}
            <button type="button" class="btn btn-xs btn-primary" data-board-complete="${esc(t.id)}">${t.patch_blob_hash ? '✓ Approve &amp; Apply Patch' : '✓ Approve Done'}</button>
            <button type="button" class="btn btn-xs" data-board-rework="${esc(t.id)}">↺ Rework</button>
          </div>
        </div>
        <div class="muted" style="font-size:12px;">${esc(t.result_summary || t.description)}</div>
        ${shownDiff ? renderDiffLinesHtml(shownDiff) : ''}
      </div>`;
    }).join('');

    const failHtml = (att.failed_tasks || []).map((t) => `<div class="card card-urgent">
      <div class="panel-header">
        <div class="row-gap">
          <span class="tag tag-danger">FAILED</span>
          <strong>${esc(t.title)}</strong>
          <span class="badge mono">${esc(t.id)}</span>
          <span class="tag">@${esc(t.owner_bot)}</span>
        </div>
        <div class="row-gap">
          ${t.worker_session_id ? `<button type="button" class="btn btn-xs" data-live-worker-task="${esc(t.id)}">👁 Inspect</button>` : ''}
          <button type="button" class="btn btn-xs btn-primary" data-board-retry="${esc(t.id)}">↺ Retry Task</button>
        </div>
      </div>
      <div class="error-text" style="font-size:12px;">${esc(t.error || 'Execution failed')}</div>
    </div>`).join('');

    const sigHtml = (att.unread_signals || []).map((sg) => `<div class="card">
      <div class="panel-header">
        <div class="row-gap">
          <span class="tag ${sg.kind === 'error' ? 'tag-danger' : 'tag-accent'}">@${esc(sg.bot_slug)}</span>
          <span class="badge mono">${esc(sg.project_name)}</span>
          <strong>${esc(sg.title)}</strong>
        </div>
        <button type="button" class="btn btn-xs" data-select-bot="${esc(sg.bot_slug)}">Open @${esc(sg.bot_slug)} ↗</button>
      </div>
      <div class="muted" style="font-size:12px;">${esc(sg.summary)}</div>
    </div>`).join('');

    const cardHtml = (att.pending_cards || []).map((item) => {
      const c = item.card;
      return `<div class="card card-action">
        <div class="panel-header">
          <div><span class="tag">${esc(c.attention)}</span> <span class="badge mono">${esc(item.project_name)}</span> <strong>${esc(c.title)}</strong></div>
        </div>
        <div>${esc(c.summary)}</div>
        <div class="row-gap">${(c.options || []).map((o) => `<button type="button" class="btn btn-xs ${o.style === 'danger' ? 'btn-danger' : 'btn-primary'}" data-action="resolve-card" data-project-id="${esc(item.project_id)}" data-card-id="${esc(c.id)}" data-choice="${esc(o.id)}">${esc(o.label)}</button>`).join('')}</div>
      </div>`;
    }).join('');

    main.innerHTML = `<div class="view-scroll">
      <div class="panel-header" style="margin-bottom:12px;">
        <div class="row-gap">
          <h1 style="margin:0;">★ Attention Queue</h1>
          <span class="badge mono">${att.total_count} item(s) waiting</span>
        </div>
        <button type="button" class="btn btn-xs" id="att-refresh-btn">↻ Refresh</button>
      </div>
      <div class="attention-grid">${apHtml}${revHtml}${failHtml}${cardHtml}${sigHtml}</div>
    </div>`;
  }

  function openActivityDrawer() {
    if (state.focusMode) applyFocusMode(false);
    state.drawerOpen = true;
    state.drawerTab = 'activity';
    updateChrome();
  }

  // Opens the chat's model editor (the same panel as the composer's Roles button).
  async function openModelEditor() {
    if (state.view !== 'chat' && state.view !== 'bot') {
      state.view = 'chat';
      state.activeBotSlug = null;
      updateChrome();
    }
    const ctx = activeComposerContext();
    if (ctx.mode !== 'bot' && !ctx.sid) {
      const created = await apiFetch('/api/sessions', { method: 'POST', body: JSON.stringify({ title: 'New chat' }) });
      state.sessionsByProject[state.activeProjectId] = created.id;
      await refreshSnapshot(false);
    }
    state.sessionModelEditorOpen = true;
    const latestCtx = activeComposerContext();
    discoverMissingProvidersForSpecs([latestCtx.effOrch, latestCtx.effWorker]);
    if (state.discoveredModels.length === 0) refreshDiscoveredModels(true);
    renderView();
    document.getElementById('session-model-form')?.scrollIntoView({ block: 'nearest' });
  }

  function openInspector(tab, { showContext = false } = {}) {
    state.inspectorShowContext = showContext;
    state.view = 'inspector';
    state.activeBotSlug = null;
    state.inspectorTab = tab;
    updateChrome();
    renderView();
    if (tab === 'knowledge') refreshKnowledge();
    if (tab === 'mcp') refreshMcpCatalog();
    if (tab === 'workspace') refreshWorkspace();
    if (tab === 'policy') refreshGrants();
  }

  // The standing approvals the active chat has given ("Allow all calls of a tool in this chat" and
  // "Allow a command prefix in this chat"), as the kernel reports them.
  async function refreshGrants() {
    const pid = state.activeProjectId;
    const sid = activeSessionId();
    if (!pid || !sid) return;
    try {
      const grants = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/grants`);
      state.grantsBySession[sessionKey(pid, sid)] = grants;
      if (pid === state.activeProjectId && state.view === 'inspector' && state.inspectorTab === 'policy') renderView();
    } catch (err) { showToast(err.message, true); }
  }

  function grantHtml(g) {
    if (g.kind === 'always_command') return `<code>${esc(g.prefix)} …</code> commands, in every chat on this workspace`;
    if (g.kind === 'folder') {
      return `Folder <code>${esc(g.path)}</code>: ${g.write ? 'read and write' : 'read'}, ${g.always ? 'in every chat on this workspace' : 'in this chat'}`;
    }
    return g.kind === 'tool'
      ? `Every <code>${esc(g.tool)}</code> call in this chat`
      : `<code>${esc(g.prefix)} …</code> commands in <code>${esc(g.tool)}</code>, in this chat`;
  }

  // The word and look of one policy decision. A request for approval says how it ended: an
  // earlier approval covered it (STANDING, nobody was asked), the person allowed it, declined it,
  // or it is still waiting (ASK). The terminal UI uses the same words.
  function auditBadge(a) {
    const effect = String((a && a.effect) || '');
    if (effect === 'allow') return { label: 'ALLOW', cls: 'tag-ok' };
    if (effect === 'deny') return { label: 'DENY', cls: 'tag-danger' };
    if (effect === 'require_approval') {
      if (a.settled === 'standing') return { label: 'STANDING', cls: 'tag-ok' };
      if (a.settled === 'approved') return { label: 'APPROVED', cls: 'tag-ok' };
      if (a.settled === 'declined') return { label: 'DECLINED', cls: 'tag-danger' };
      return { label: 'ASK', cls: 'tag-warn' };
    }
    return { label: effect.toUpperCase() || '?', cls: '' };
  }

  // The "Allow ahead of a prompt" form: a folder outside the workspace, or a command prefix.
  // What is typed is kept in state so a refresh of the view does not wipe it.
  function allowFormHtml() {
    const d = state.allowDraft;
    const folder = d.kind === 'folder';
    return `<form id="allow-form" class="allow-form" autocomplete="off">
      <label class="field">What to allow
        <select id="allow-kind" name="kind">
          <option value="folder"${folder ? ' selected' : ''}>A folder outside the workspace</option>
          <option value="command"${folder ? '' : ' selected'}>A command, such as cargo check</option>
        </select>
      </label>
      <label class="field"><span id="allow-value-label">${folder ? 'Folder' : 'Command'}</span>
        <input id="allow-value" name="value" type="text" required value="${esc(d.value)}"
          placeholder="${folder ? '~/notes' : 'cargo check'}">
      </label>
      <div id="allow-folder-options" class="row-gap${folder ? '' : ' hidden'}">
        <label class="check-label"><input id="allow-write" name="write" type="checkbox"${d.write ? ' checked' : ''}> Let it change files there too</label>
        <label class="check-label"><input id="allow-always" name="always" type="checkbox"${d.always ? ' checked' : ''}> In every chat on this workspace</label>
      </div>
      <div class="muted field-help">${folder
        ? 'Reading is always included. Without “every chat”, it lasts for this chat until the project is closed or epiCradle restarts.'
        : 'Allowed for good on this workspace. Only plain commands can be allowed this way: anything risky still asks each time.'}</div>
      <div id="allow-error" role="alert" class="error-text">${esc(d.error)}</div>
      <div><button type="submit" class="btn btn-primary">Allow</button></div>
    </form>`;
  }

  // What tainted the chat, and the way out: review it, then treat the chat as clean.
  function taintCardHtml(snapshot) {
    if (!snapshot || !snapshot.tainted) return '';
    return `<div class="card" id="taint-card"><h3>This chat read untrusted content</h3>
      <div class="muted field-help">The outside text is still in this chat's history. After you have reviewed it, you can treat the chat as clean from here: approvals are remembered again and network commands are no longer blocked because of it. Content it reads later taints it again.</div>
      <div><button type="button" class="btn btn-danger" data-action="untaint">Mark as reviewed…</button></div>
    </div>`;
  }

  // `/allow`: give a standing approval before the agent asks for it. The kernel checks it as
  // strictly as an answer to a prompt, and says why when it refuses.
  async function submitAllowForm(form) {
    const pid = state.activeProjectId;
    const sid = activeSessionId();
    if (!sid) return;
    const draft = state.allowDraft;
    const typed = draft.value.trim();
    const quoted = /^(["'])(.*)\1$/.exec(typed);
    const value = (quoted ? quoted[2] : typed).trim();
    const showError = (message) => {
      draft.error = message;
      const slot = document.getElementById('allow-error');
      if (slot) slot.textContent = message;
    };
    if (!value) {
      showError(draft.kind === 'folder' ? 'Enter a folder.' : 'Enter a command, such as cargo check.');
      return;
    }
    const grant = draft.kind === 'folder'
      ? { kind: 'folder', path: value, write: draft.write, always: draft.always }
      : { kind: 'always_command', prefix: value };
    const submit = form.querySelector('[type=submit]');
    if (submit) submit.disabled = true;
    try {
      const recorded = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/grants`, {
        method: 'POST', body: JSON.stringify(grant),
      });
      draft.value = '';
      draft.error = '';
      const summary = document.createElement('div');
      summary.innerHTML = grantHtml(recorded);
      showToast(`Allowed: ${summary.textContent}`);
      if (pid === state.activeProjectId && sid === activeSessionId()) await refreshGrants();
    } catch (err) {
      showError(err.message);
    } finally {
      if (submit && submit.isConnected) submit.disabled = false;
    }
  }

  // `/untaint`: the person reviewed what the chat read, so it is treated as clean from here.
  // It asks first, because the outside text stays in the chat's history.
  async function untaintActiveChat() {
    const sid = activeSessionId();
    if (!sid) return;
    const ok = await openConfirmDialog({
      title: 'Treat this chat as clean?',
      message: "The outside text is still in this chat's history. Only continue once you have reviewed it. From here approvals are remembered again and network commands are no longer blocked because of it. Content the chat reads later taints it again.",
      confirmLabel: 'Treat as clean',
      danger: true,
    });
    if (!ok || sid !== activeSessionId()) return;
    await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/untaint`, { method: 'POST', body: '{}' });
    showToast('This chat is treated as clean from here. Approvals you give are remembered again.');
    await refreshSnapshot(false);
  }

  async function refreshWorkspace() {
    const pid = state.activeProjectId;
    try {
      const workspace = await apiFetch('/api/workspace');
      if (pid !== state.activeProjectId) return;
      state.workspace = workspace;
      if (state.view === 'inspector' && state.inspectorTab === 'workspace') renderView();
      return workspace;
    } catch (err) { showToast(err.message, true); }
  }

  function shortTokens(n) {
    n = Number(n) || 0;
    if (n < 1000) return String(n);
    if (n < 10000) return `${(n / 1000).toFixed(1)}k`;
    if (n < 1000000) return `${Math.round(n / 1000)}k`;
    return `${(n / 1000000).toFixed(1)}M`;
  }

  function renderWorkspace(s) {
    const sid = activeSessionId();
    const meter = state.sessionMeters[sessionKey(state.activeProjectId, sid)];
    const map = s.repo_map || {};
    const ws = state.workspace;
    const files = ws?.harness_files || [];
    const details = (title, text, open = false) => `<details class="card"${open ? ' open' : ''}><summary>${esc(title)}</summary>
      <pre class="code-box">${esc(text)}</pre></details>`;
    return `<div class="workspace-summary">
      <div class="section-head">PROJECT · policy ${esc(s.approval_mode)}</div>
      <div class="panel-header"><h1>${esc(s.project.name)}</h1>
        <button class="btn btn-xs" data-project-command="/new">+ New chat</button>
      </div>
      <div class="mono muted">${esc(s.project.path)}</div>
      <div class="workspace-stats">
        <div><strong>${esc(map.files_indexed ?? '—')}</strong>Indexed files</div>
        <div><strong>${esc(map.total_symbols ?? '—')}</strong>Symbols</div>
        <div><strong>${ws ? files.length : '—'}</strong>Harness files</div>
        <div><strong>${s.pending_cards.length}</strong>Inbox items</div>
      </div></div>
      <div class="card">
        <div class="panel-header"><strong>${esc(activeSessionObj()?.title || sid || 'Start a chat to track usage')}</strong>
          ${sid ? '<button class="btn btn-xs" data-project-command="/meter">Refresh usage</button>' : ''}</div>
        ${meter ? `<progress aria-label="Estimated context" max="100" value="${Number(meter.context_pct)}"></progress>
          <div class="mono">${Number(meter.context_pct).toFixed(1)}% estimated context · ${esc(meter.est_context_tokens)} / ${esc(meter.context_window)} tokens (estimate)</div>
          <div class="mono">$${Number(meter.spent_usd).toFixed(4)}${meter.max_budget_usd != null ? ' of $' + esc(meter.max_budget_usd) : ''} · ${esc(meter.turns)}${meter.max_turns ? ' / ' + esc(meter.max_turns) : ''} turns${meter.max_output_tokens ? ' · output cap ' + esc(meter.max_output_tokens) : ''}</div>
          ${meter.worktree_path ? `<div class="mono muted">${esc(meter.worktree_path)}</div>` : ''}` : ''}
        ${sid ? `<div class="row-gap session-tools">
          ${recordButton("budget")}
          <button class="btn btn-xs btn-primary" data-project-command="/checkpoint">Save checkpoint</button>
          <button class="btn btn-xs" data-project-command="/checkpoints">Checkpoints</button>
          <button class="btn btn-xs" data-project-command="/telemetry">Download telemetry</button>
          <button class="btn btn-xs" data-project-command="/reflect">Record lessons</button>
        </div>` : ''}
      </div>
      ${details('Code map', map.summary || 'No indexed sources')}
      ${details('Project instruction files', files.join('\n') || 'No instruction files loaded')}
      ${details('What fills the context, and where it came from', JSON.stringify(s.context_bundle?.census, null, 2), state.inspectorShowContext)}
      ${details('What this machine can run', JSON.stringify(s.local_capabilities, null, 2))}
      <button class="btn" data-project-command="/swarm">Workers</button>
      <button class="btn" data-project-command="/mermaid">Diagrams</button>
    `;
  }

  function renderInspectorView(main, s) {
    const tab = state.inspectorTab || 'knowledge';
    let bodyHtml = '';
    const views = { workspace: renderWorkspace, crew: renderCrewView, inbox: renderInboxView,
      missions: renderMissionsView, artifacts: renderArtifactsView, xray: renderXRayView };
    if (views[tab]) {
      bodyHtml = views[tab](s);
    } else if (tab === 'knowledge') {
      const entries = state.knowledgeEntries || [];
      const rows = entries.map((e) => {
        const tierCls = e.tier === 'directive' ? 'tag-accent' : (e.tier === 'verified' ? 'tag-ok' : 'tag-warn');
        const nextBtn = e.tier === 'hypothesis'
          ? `<button type="button" class="btn btn-xs btn-ok" data-know-promote="${esc(e.id)}" data-know-tier="verified">Verify ↑</button>`
          : (e.tier === 'verified'
            ? `<button type="button" class="btn btn-xs btn-primary" data-know-promote="${esc(e.id)}" data-know-tier="directive">Make standing rule ↑</button>`
            : '');
        return `<tr>
          <td><span class="tag ${tierCls} mono">${esc(e.tier)}</span>${e.tainted ? ' <span class="tag tag-danger">tainted</span>' : ''}</td>
          <td class="mono">${esc(e.key)}${e.project_scope ? `<div class="muted" style="font-size:10.5px;">scope: ${esc(e.project_scope)}</div>` : ''}</td>
          <td>${esc(e.content)}</td>
          <td class="mono muted">@${esc(e.author_bot)}</td>
          <td class="row-gap">${nextBtn}<button type="button" class="btn btn-xs btn-ghost" data-know-delete="${esc(e.id)}">✕</button></td>
        </tr>`;
      }).join('') || '<tr><td colspan="5" class="muted">No shared knowledge yet. Add a fact or rule above; every bot can read it.</td></tr>';
      bodyHtml = `<div class="card" style="margin-bottom:12px;">
        <div class="section-head"><span>SHARE KNOWLEDGE ACROSS PROJECTS</span></div>
        <form id="knowledge-add-form" class="todo-quick-form">
          <input id="know-key" type="text" placeholder="Key (e.g. api-auth-rule)" required />
          <select id="know-tier">
            <option value="verified">Verified fact</option>
            <option value="directive">Standing rule (all bots)</option>
            <option value="hypothesis">Hypothesis</option>
          </select>
          <input id="know-scope" type="text" placeholder="Project (optional)" />
          <input id="know-content" type="text" placeholder="A short fact or standing rule…" required />
          <button type="submit" class="btn btn-xs btn-primary">+ Save</button>
        </form>
      </div>
      <div class="card">
        <table class="data-table">
          <thead><tr><th>Tier</th><th>Key</th><th>Knowledge</th><th>Author</th><th>Actions</th></tr></thead>
          <tbody>${rows}</tbody>
        </table>
      </div>`;
    } else if (tab === 'mcp') {
      const snap = state.mcpCatalogData?.mcp_snapshot || s.mcp_snapshot;
      const srvRows = (snap?.servers || []).map((sv) => `<tr>
        <td class="mono">${esc(sv.name)}</td>
        <td class="mono">${esc(sv.command)}</td>
        <td>${sv.connected ? '<span class="tag tag-ok">connected</span>' : '<span class="tag">not started yet</span>'}</td>
        <td class="mono">${esc(sv.tool_count)}</td>
        <td class="error-text">${esc(sv.last_error || '')}</td>
      </tr>`).join('') || '<tr><td colspan="5" class="muted">No MCP servers are configured. Configured servers appear here.</td></tr>';
      bodyHtml = `<div class="card" style="margin-bottom:12px;">
        <div class="panel-header"><strong>MCP servers</strong><span class="badge mono">${esc(snap?.connected_count ?? "—")} connected · ${esc(snap?.total_tools ?? "—")} tools</span></div>
        <table class="data-table"><thead><tr><th>Server</th><th>Target</th><th>State</th><th>Tools</th><th>Status</th></tr></thead><tbody>${srvRows}</tbody></table>
      </div>
      <div class="two-col">
        <div class="card"><button class="btn" data-project-command="/swarm">Workers</button><h3>Mesh peers (${(s.mesh_nodes || []).length})</h3><pre class="code-box">${esc(JSON.stringify(s.mesh_nodes || [], null, 2))}</pre></div>
        <div class="card"><h3>Principals &amp; channels</h3><pre class="code-box">${esc(JSON.stringify({ principals: s.shared_principals || [], channels: s.channel_bridges || [] }, null, 2))}</pre></div>
      </div>
      `;
    } else {
      bodyHtml = renderPolicyView(s);
    }

    // A refresh redraws the view while someone types a folder to allow. Keep the cursor there.
    const typing = document.activeElement;
    const keepInspectorFocus = typing?.dataset?.inspectorTab;
    const keepTrustFocus = typing?.dataset?.action === 'workspace-trust';
    const previousScroll = main.querySelector('.view-scroll');
    const scrollTop = previousScroll?.dataset.section === tab && previousScroll.dataset.project === s.project.id
      ? previousScroll.scrollTop : 0;
    const keepAllowFocus = Boolean(typing && typing.id === 'allow-value' && tab === 'policy');
    const caret = keepAllowFocus ? typing.selectionStart : 0;
    main.innerHTML = `<div class="view-scroll inspector-view" data-section="${esc(tab)}" data-project="${esc(s.project.id)}">
      <div class="panel-header" style="margin-bottom:10px;">
        <h1>Inspector</h1><span class="badge mono">${esc(s.project.name)}</span>
      </div>
      <nav class="inspector-tabs" aria-label="Inspector sections">
        ${Object.entries(inspectorTabs).map(([key, label]) =>
          `<button type="button" class="pill" aria-pressed="${key === tab}" data-inspector-tab="${key}">${label}</button>`).join('')}
      </nav>
      ${bodyHtml}
    </div>`;
    main.firstElementChild.scrollTop = scrollTop;
    if (keepInspectorFocus) {
      [...main.querySelectorAll('[data-inspector-tab]')].find(el => el.dataset.inspectorTab === keepInspectorFocus)?.focus({ preventScroll: true });
    }
    if (keepTrustFocus) main.querySelector('[data-action="workspace-trust"]')?.focus({ preventScroll: true });
    if (keepAllowFocus) {
      const field = document.getElementById('allow-value');
      if (field) {
        field.focus();
        field.setSelectionRange(caret, caret);
      }
    }
  }

  function renderView() {
    const main = document.getElementById('main-panel');
    state.canvasIframe = null;
    if (state.view === 'attention' || state.view === 'board') {
      const active = document.activeElement;
      const card = active?.closest('[data-question-card]');
      if (state.view === 'attention') renderAttentionView(main);
      else renderBoardView(main);
      if (card) restoreQuestionFocus(card, active);
      return;
    }
    if (state.view === 'canvases') {
      renderCanvasesView(main);
      return;
    }
    if (state.view === 'bot' && state.activeBotSlug) {
      renderBotView(main);
      return;
    }
    const s = activeSnapshot();
    if (!s) {
      main.innerHTML = '<div class="view-scroll"><div class="card"><span class="muted">Loading your project… If this stays, check that epiCradle is still running.</span></div></div>';
      return;
    }

    if (state.view === 'chat') {
      renderChatShell(main, s);
      return;
    }
    if (state.view === 'inspector') {
      renderInspectorView(main, s);
      return;
    }
    renderBotView(main);
  }

  function computeBoardWaves(tasks) {
    const byId = {};
    for (const t of tasks) byId[t.id] = t;
    const depthMemo = {};
    const visiting = new Set();
    function waveOf(id) {
      if (depthMemo[id] !== undefined) return depthMemo[id];
      if (visiting.has(id)) return 0;
      visiting.add(id);
      const t = byId[id];
      let d = 0;
      if (t && Array.isArray(t.depends_on)) {
        for (const dep of t.depends_on) {
          if (byId[dep]) {
            d = Math.max(d, waveOf(dep) + 1);
          }
        }
      }
      visiting.delete(id);
      depthMemo[id] = d;
      return d;
    }
    const waves = [];
    for (const t of tasks) {
      const w = waveOf(t.id);
      while (waves.length <= w) waves.push([]);
      waves[w].push(t);
    }
    return waves;
  }

  function renderBoardCardHtml(t, byId) {
    const isConv = Array.isArray(t.depends_on) && t.depends_on.length >= 2;
    const colBadgeCls = t.column === 'done'
      ? 'tag-ok'
      : (t.column === 'failed' || t.column === 'blocked'
        ? 'tag-danger'
        : (t.column === 'in_review' ? 'tag-warn' : (t.column === 'in_progress' ? 'tag-accent' : '')));
    const depsHtml = (t.depends_on || []).map((depId) => {
      const up = byId[depId];
      let cls = '';
      let mark = '○';
      if (up) {
        if (up.column === 'done') { cls = 'board-dep-done'; mark = '✓'; }
        else if (up.column === 'failed' || up.column === 'blocked') { cls = 'board-dep-failed'; mark = '✗'; }
        else if (up.column === 'in_progress' || up.column === 'in_review') { cls = 'board-dep-running'; mark = '◔'; }
      }
      return `<span class="board-dep-chip ${cls}" title="Depends on ${esc(depId)}">← ${esc(depId)} ${mark}</span>`;
    }).join('');
    const critHtml = (t.acceptance_criteria && t.acceptance_criteria.length > 0)
      ? `<div class="muted" style="font-size:11px;">✓ ${esc(t.acceptance_criteria.slice(0, 2).join(' · '))}${t.acceptance_criteria.length > 2 ? ` (+${t.acceptance_criteria.length - 2})` : ''}</div>`
      : '';
    const summaryHtml = t.error
      ? `<div class="error-text" style="font-size:11px; margin-top:2px;">${esc(t.error)}</div>`
      : (t.result_summary ? `<div class="muted" style="font-size:11px; margin-top:2px;">${esc(t.result_summary)}</div>` : '');
    const diffHtml = t.diff_preview
      ? `<details class="tool-card"><summary><span class="mono" style="font-size:11px;">Diff in the worker's worktree</span></summary><pre class="code-box" style="max-height:160px;overflow:auto;">${esc(t.diff_preview)}</pre></details>`
      : '';
    const apHtml = t.pending_approval
      ? (() => {
        const bProj = t.pending_approval.project_id || t.project_id || '';
        if (t.pending_approval.question) return renderQuestionCardHtml(t.pending_approval, { projectId: bProj });
        const bTrustBtn = t.pending_approval.repo_trusted === false && bProj && bProj !== '__bots__'
          ? `<button type="button" class="btn btn-xs" data-trust-project="${esc(bProj)}" data-trust-name="${esc(t.pending_approval.project_name || t.project_name || bProj)}" title="Trust this workspace to enable scripts, LSP, MCP, Auto mode and detected cache writes">🔓 Trust</button>`
          : '';
        return `<div class="board-inline-approval">
          <div><span class="tag tag-warn">APPROVAL (${esc(t.pending_approval.risk)})</span> <strong>${esc(t.pending_approval.tool_name)}</strong></div>
          ${(t.pending_approval.project_path || t.project_path) ? `<div class="mono muted" style="font-size:10.5px;">📁 ${esc(t.pending_approval.project_path || t.project_path)}</div>` : ''}
          ${renderApprovalBodyHtml(t.pending_approval, { compact: true })}
          <div class="row-gap" style="flex-wrap:wrap;">
            ${approvalAllowButtons(t.pending_approval, bProj, 'xs')}
            <button type="button" class="btn btn-xs btn-danger" data-approve-call="${esc(t.pending_approval.call_id)}" data-decision="deny" data-approve-project="${esc(bProj)}">Deny</button>
             <button type="button" class="btn btn-xs btn-danger" data-approve-call="${esc(t.pending_approval.call_id)}" data-decision="deny" data-deny-reason="1" data-approve-project="${esc(bProj)}" title="Deny, and tell the model why">Deny with reason…</button>
            ${bTrustBtn}
          </div>
        </div>`;
      })()
      : '';

    const acts = [];
    if (t.worker_session_id && t.project_id) {
      acts.push(`<button type="button" class="btn btn-xs" data-live-worker-task="${esc(t.id)}">👁 Live Worker</button>`);
      acts.push(`<button type="button" class="btn btn-xs" data-inspect-bot-task="${esc(t.worker_session_id)}" data-project-id="${esc(t.project_id)}">Session ↗</button>`);
    }
    if (t.column === 'in_review' || t.column === 'ready' || t.column === 'in_progress') {
      acts.push(`<button type="button" class="btn btn-xs btn-primary" data-board-complete="${esc(t.id)}">${t.patch_blob_hash && !t.patch_applied ? 'Approve &amp; Apply ✓' : 'Approve Done ✓'}</button>`);
    }
    if (t.column === 'in_review') {
      acts.push(`<button type="button" class="btn btn-xs" data-board-rework="${esc(t.id)}">↺ Rework</button>`);
    }
    if (t.column === 'failed' || t.column === 'blocked') {
      acts.push(`<button type="button" class="btn btn-xs" data-board-retry="${esc(t.id)}">↺ Retry</button>`);
    }
    if (t.column === 'ready') {
      acts.push(`<button type="button" class="btn btn-xs" data-board-run-one="${esc(t.id)}">▶ Run</button>`);
    }
    acts.push(`<button type="button" class="btn btn-xs btn-ghost" data-board-delete="${esc(t.id)}" title="Remove task">✕</button>`);

    return `<div class="board-card${isConv ? ' board-card-convergence' : ''}">
      <div class="board-card-head">
        <div>
          <div class="board-card-title">${esc(t.title)}</div>
          <div class="mono muted" style="font-size:10.5px;">${esc(t.id)}</div>
        </div>
        <span class="tag ${colBadgeCls}">${esc(t.column)}</span>
      </div>
      <div class="board-card-meta">
        <span class="tag tag-accent">@${esc(t.owner_bot)}</span>
        ${t.reviewer_bot && t.reviewer_bot !== t.owner_bot ? `<span class="tag tag-warn">Rev: @${esc(t.reviewer_bot)}</span>` : ''}
        <span class="badge mono" title="${esc(t.project_path || t.project_name || '')}">${esc(t.project_name || 'cross-project')}</span>
        <span class="tag">${esc(t.agent_class)}</span>
        ${t.patch_applied ? '<span class="tag tag-ok">Patch Applied</span>' : (t.patch_blob_hash ? '<span class="tag tag-warn">Patch Ready</span>' : (t.use_worktree ? '<span class="tag">worktree</span>' : ''))}
        ${isConv ? '<span class="tag tag-accent">⚡ Convergence</span>' : ''}
        ${t.review_required ? '<span class="tag tag-warn">Review Gate</span>' : ''}
      </div>
      ${depsHtml ? `<div class="board-card-meta">${depsHtml}</div>` : ''}
      <div style="font-size:12px; color:var(--text-soft, var(--muted));">${esc(t.description)}</div>
      ${critHtml}
      ${summaryHtml}
      ${diffHtml}
      ${apHtml}
      <div class="board-card-actions">${acts.join('')}</div>
    </div>`;
  }

  function renderMailboxSectionHtml(messages, fixedFromBot = null) {
    const botOpts = `<option value="all">@all (Broadcast)</option>` + (state.bots || []).map((b) => `<option value="${esc(b.slug)}">@${esc(b.slug)} (${esc(b.display_name)})</option>`).join('');
    const rows = (messages || []).slice(0, 25).map((m) => `<div class="mailbox-row">
      <div class="panel-header">
        <span class="row-gap">
          <span class="tag tag-accent">@${esc(m.from_bot)} → @${esc(m.to_bot)}</span>
          <span class="tag">${esc(m.kind)}</span>
          <strong>${esc(m.subject)}</strong>
        </span>
        ${m.related_task_id ? `<span class="badge mono">${esc(m.related_task_id)}</span>` : ''}
      </div>
      <div class="muted" style="font-size:12px;">${esc(m.body)}</div>
    </div>`).join('') || '<div class="muted" style="font-size:12px;">No peer messages yet. Bots post handoffs, review requests, and decisions here automatically.</div>';

    return `<div class="mailbox-panel">
      <div class="panel-header">
        <strong style="font-size:13px;">Peer Bot Mailbox (${(messages || []).length})</strong>
        <span class="muted" style="font-size:11.5px;">Constructive peer-to-peer Bot coordination &amp; handoffs</span>
      </div>
      <form id="mailbox-send-form" class="mailbox-composer" data-from-bot="${esc(fixedFromBot || 'operator')}">
        <select id="mb-to-bot">${botOpts}</select>
        <select id="mb-kind">
          <option value="handoff">handoff</option>
          <option value="review_request">review_request</option>
          <option value="question">question</option>
          <option value="decision">decision</option>
          <option value="broadcast">broadcast</option>
        </select>
        <input id="mb-subject" type="text" placeholder="Subject…" required />
        <input id="mb-body" type="text" placeholder="Message body (recipient wakes automatically)…" required />
        <button type="submit" class="btn btn-xs btn-primary">Send</button>
      </form>
      <div class="mailbox-feed">${rows}</div>
    </div>`;
  }

  function renderBoardView(main) {
    const bd = state.boardData;
    if (!bd) {
      main.textContent = state.boardError ? 'Board unavailable · ' + state.boardError : 'Loading board…';
      return;
    }
    const allTasks = bd.tasks || [];
    const byId = {};
    for (const t of allTasks) byId[t.id] = t;

    const filtered = allTasks.filter((t) => {
      if (state.boardFilterBot && t.owner_bot !== state.boardFilterBot) return false;
      if (state.boardFilterProject && t.project_id !== state.boardFilterProject) return false;
      if (state.boardFilterEpic && t.epic_id !== state.boardFilterEpic) return false;
      return true;
    });

    const readyCount = allTasks.filter((t) => t.column === 'ready').length;
    const doneCount = allTasks.filter((t) => t.column === 'done').length;
    const epics = Array.from(new Set(allTasks.map((t) => t.epic_id).filter(Boolean)));
    const epicCounts = {};
    for (const t of allTasks) {
      if (t.epic_id) epicCounts[t.epic_id] = (epicCounts[t.epic_id] || 0) + 1;
    }
    const compareEpicId = state.boardFilterEpic && (epicCounts[state.boardFilterEpic] || 0) >= 2
      ? state.boardFilterEpic
      : epics.find((ep) => (epicCounts[ep] || 0) >= 2) || '';
    const compareCount = compareEpicId ? (epicCounts[compareEpicId] || 0) : 0;
    const botFilterOpts = '<option value="">All Bots</option>' + (state.bots || []).map((b) => `<option value="${esc(b.slug)}"${state.boardFilterBot === b.slug ? ' selected' : ''}>@${esc(b.slug)}</option>`).join('');
    const projFilterOpts = '<option value="">All Projects</option>' + (state.projects || []).map((p) => `<option value="${esc(p.id)}"${state.boardFilterProject === p.id ? ' selected' : ''}>${esc(p.name)}</option>`).join('');
    const epicFilterOpts = '<option value="">All Epics</option>' + epics.map((ep) => `<option value="${esc(ep)}"${state.boardFilterEpic === ep ? ' selected' : ''}>${esc(ep)}</option>`).join('');
    const activeWorkers = allTasks.filter((t) => t.column === 'in_progress').length;
    const maxWorkers = bd.max_parallel_workers;
    const maxParOpts = Array.from({ length: 16 }, (_, i) => i + 1).map((n) => `<option value="${n}"${maxWorkers === n ? ' selected' : ''}>Parallel: ${n}</option>`).join('');

    const totalF = filtered.length;
    const fDone = filtered.filter((t) => t.column === 'done').length;
    const fRun = filtered.filter((t) => t.column === 'in_progress').length;
    const fRev = filtered.filter((t) => t.column === 'in_review').length;
    const fBlocked = filtered.filter((t) => t.column === 'blocked' || t.column === 'failed').length;
    const pctDone = totalF > 0 ? Math.round((fDone / totalF) * 100) : 0;
    const pctRun = totalF > 0 ? Math.round((fRun / totalF) * 100) : 0;
    const pctRev = totalF > 0 ? Math.round((fRev / totalF) * 100) : 0;
    const progressHtml = totalF === 0 ? '' : `<div class="board-progress-strip">
      <strong class="mono">${fDone}/${totalF} Done (${pctDone}%)</strong>
      <div class="board-progress-track">
        <div class="board-progress-fill-done" style="width:${pctDone}%;"></div>
        <div class="board-progress-fill-run" style="width:${pctRun}%;"></div>
        <div class="board-progress-fill-rev" style="width:${pctRev}%;"></div>
      </div>
      <span class="tag tag-accent">${fRun} Running</span>
      <span class="tag tag-warn">${fRev} In Review</span>
      ${fBlocked > 0 ? `<span class="tag tag-danger">${fBlocked} Halted</span>` : ''}
    </div>`;

    let boardBodyHtml = '';
    if (state.boardMode === 'waves') {
      const waves = computeBoardWaves(filtered);
      boardBodyHtml = waves.length === 0
        ? '<div class="card"><span class="muted">No tasks on the board yet. Ask @lead to break an initiative into tasks, or click <strong>+ New Task</strong>.</span></div>'
        : `<div class="dag-waves-row">${waves.map((wTasks, idx) => `<div class="dag-wave-col">
            <div class="kanban-col-head"><span>Step ${idx + 1}${idx === 0 ? ' · can start now' : ' · waits for earlier steps'}</span><span>${wTasks.length}</span></div>
            ${wTasks.map((t) => renderBoardCardHtml(t, byId)).join('')}
          </div>`).join('')}</div>`;
    } else {
      const cols = [
        { key: 'backlog', label: 'Backlog' },
        { key: 'ready', label: 'Ready' },
        { key: 'in_progress', label: 'In Progress' },
        { key: 'in_review', label: 'In Review' },
        { key: 'done', label: 'Done' },
        { key: 'halted', label: 'Blocked / Failed' },
      ];
      boardBodyHtml = `<div class="kanban-grid">${cols.map((c) => {
        const items = c.key === 'halted'
          ? filtered.filter((t) => t.column === 'blocked' || t.column === 'failed')
          : filtered.filter((t) => t.column === c.key);
        return `<div class="kanban-col">
          <div class="kanban-col-head"><span>${esc(c.label)}</span><span>${items.length}</span></div>
          ${items.length === 0 ? '<div class="muted" style="font-size:11.5px;">Empty</div>' : items.map((t) => renderBoardCardHtml(t, byId)).join('')}
        </div>`;
      }).join('')}</div>`;
    }

    main.innerHTML = `<div class="board-shell">
      <div class="board-toolbar">
        <div class="row-gap" style="flex-wrap:wrap;">
          <strong style="font-size:14px;">▦ Board (all projects)</strong>
          <div class="pill-group">
            <button type="button" class="pill${state.boardMode === 'kanban' ? ' active' : ''}" data-board-mode="kanban">Kanban</button>
            <button type="button" class="pill${state.boardMode === 'waves' ? ' active' : ''}" data-board-mode="waves">By dependency</button>
          </div>
          <select id="board-filter-bot" style="max-width:130px;">${botFilterOpts}</select>
          <select id="board-filter-project" style="max-width:155px;">${projFilterOpts}</select>
          ${epics.length > 0 ? `<select id="board-filter-epic" style="max-width:155px;">${epicFilterOpts}</select>` : ''}
        </div>
        <div class="row-gap" style="flex-wrap:wrap;">
          <span class="tag ${activeWorkers > 0 ? 'tag-accent' : ''}" title="Workers running now, out of the number allowed at once">Workers: ${activeWorkers}/${maxWorkers}</span>
          <select id="board-max-parallel" style="max-width:125px;" title="Maximum concurrent worker agents in the pool (1–16)">${maxParOpts}</select>
          <button type="button" class="btn btn-xs${bd.auto_drive ? ' active-toggle' : ''}" id="board-autodrive-btn" title="When ON, tasks with satisfied dependencies automatically move Backlog → Ready and spawn parallel workers up to the pool limit without waiting for the orchestrator">Auto-Drive: ${bd.auto_drive ? 'ON' : 'OFF'}</button>
          <button type="button" class="btn btn-xs" id="board-run-ready-btn">▶ Run Ready (${readyCount})</button>
          ${compareEpicId ? `<button type="button" class="btn btn-xs btn-primary" data-compare-epic="${esc(compareEpicId)}" title="Compare parallel approach worktrees &amp; diffs side-by-side">⚡ Compare (${compareCount})</button>` : ''}
          ${doneCount > 0 ? `<button type="button" class="btn btn-xs" id="board-clear-done-btn" title="Remove completed leaf tasks">🧹 Clear Done (${doneCount})</button>` : ''}
          <button type="button" class="btn btn-xs btn-primary" id="board-new-task-btn">+ New Task</button>
          <button type="button" class="btn btn-xs" id="board-refresh-btn">↻</button>
        </div>
      </div>
      ${progressHtml}
      <div class="board-scroll">
        ${boardBodyHtml}
        ${renderMailboxSectionHtml(bd.messages || [])}
      </div>
    </div>`;
  }

  function activeComposerContext() {
    const s = activeSnapshot();
    const globalClasses = (s && s.model_classes) || {};
    const globalOrch = globalClasses.orchestrator || (s && s.model_name) || '';
    if (state.view === 'bot' && state.activeBotSlug) {
      const slug = state.activeBotSlug;
      const summary = (state.bots || []).find((b) => b.slug === slug) || null;
      const detail = state.botDetailsBySlug[slug] || null;
      const bot = (detail && detail.bot) || summary;
      const overrideClasses = (bot && bot.model_classes) || {};
      const eff = (detail && detail.effective_models) || {};
      const primaryModel = overrideClasses.orchestrator || eff.orchestrator || globalOrch || '';
      const effOrch = primaryModel;
      const effWorker = overrideClasses.coder || eff.worker || globalClasses.coder || effOrch || '';
      const hasOverride = Boolean(
        overrideClasses.lite || overrideClasses.reviewer || (overrideClasses.orchestrator && overrideClasses.orchestrator !== globalOrch)
        || (overrideClasses.coder && overrideClasses.coder !== primaryModel)
      );
      return {
        mode: 'bot',
        slug,
        sid: (bot && bot.front_desk_session_id) || null,
        globalClasses,
        globalOrch,
        overrideClasses,
        primaryModel,
        effOrch,
        effWorker,
        hasOverride,
        contextKey: `bot:${slug}`,
        targetLabel: `@${slug}`,
      };
    }
    const sid = activeSessionId();
    const sessions = (s && s.sessions) || [];
    const activeSess = sessions.find((ss) => ss.id === sid) || null;
    const overrideClasses = (activeSess && activeSess.model_classes) || {};
    const primaryModel = (activeSess && activeSess.model) || globalOrch || '';
    const effOrch = overrideClasses.orchestrator || primaryModel;
    const effWorker = overrideClasses.coder || globalClasses.coder || effOrch || '';
    const hasOverride = Boolean(
      activeSess && (
        overrideClasses.lite || overrideClasses.reviewer || (activeSess.model && activeSess.model !== globalOrch)
        || (overrideClasses.coder && overrideClasses.coder !== primaryModel)
      )
    );
    return {
      mode: 'session',
      slug: null,
      sid,
      globalClasses,
      globalOrch,
      overrideClasses,
      primaryModel,
      effOrch,
      effWorker,
      hasOverride,
      contextKey: sessionKey(state.activeProjectId, sid),
      targetLabel: 'this chat',
    };
  }

  function renderComposerDockHtml(opts) {
    const ctx = opts.ctx;
    if (state.composerProviderSessionKey !== ctx.contextKey) {
      state.composerProviderId = '';
      state.composerProviderSessionKey = ctx.contextKey;
    }

    const orchParsed = parseModelSpecClient(ctx.effOrch);
    const workerParsed = parseModelSpecClient(ctx.effWorker);
    const workerProvSelected = ctx.overrideClasses.coder ? workerParsed.provider : '';
    const workerProvForModels = workerProvSelected || orchParsed.provider;

    const orchProvOpts = buildProviderOptionsHtml(orchParsed.provider);
    const orchOpts = buildModelsForProviderHtml(orchParsed.provider, ctx.effOrch);
    const workerProvOpts = buildProviderOptionsHtml(workerProvSelected, {
      inheritProviderLabel: inheritProviderLabelText(orchParsed.provider),
    });
    const workerOpts = buildModelsForProviderHtml(workerProvForModels, ctx.overrideClasses.coder || '', { emptyModelLabel: 'Inherit default model' });

    const primaryParsed = parseModelSpecClient(ctx.primaryModel);
    const composerProv = state.composerProviderId || primaryParsed.provider || '';
    const composerProvOpts = buildProviderOptionsHtml(composerProv);
    const quickModelOpts = buildModelsForProviderHtml(composerProv, ctx.primaryModel, {
      includeCustom: true,
    });
    const composerProvInfo = providerInfo(composerProv);
    const showComposerKeyBtn = Boolean(
      composerProvInfo && composerProvInfo.requires_api_key && !composerProvInfo.configured
    );
    const composerStatusErr = composerProv ? state.providerErrors[composerProv] : '';
    const composerStatusText = composerProv && state.loadingProviders[composerProv]
      ? `Querying ${providerDisplayLabel(composerProv)} for live models…`
      : (composerStatusErr ? `Unable to find models: ${composerStatusErr}` : '');
    const composerStatusCls = composerStatusErr ? 'picker-status is-error' : (composerStatusText ? 'picker-status' : 'picker-status hidden');

    const editorTitle = ctx.mode === 'bot'
      ? `Models for @${esc(ctx.slug)}`
      : `Models for this chat`;
    const applyLabel = ctx.mode === 'bot' ? 'Apply to this bot' : 'Apply to this chat';
    const saveGlobalTitle = ctx.mode === 'bot'
      ? `Apply to @${esc(ctx.slug)} and save as the default`
      : 'Apply to this chat and save as the default';

    const sessEditorHtml = opts.showClassEditor ? `<form id="session-model-form" class="session-model-bar">
      <div class="panel-header" style="margin-bottom:8px;">
        <div>
          <strong style="font-size:12.5px;">${editorTitle}</strong>
          <div class="muted" style="font-size:11px;">Coder inherits the Orchestrator's provider unless you choose another.</div>
        </div>
        <div class="row-gap">
          <button type="button" class="btn btn-xs" id="session-model-match-primary" title="Use the Orchestrator's model for the Coder">Match Orchestrator</button>
          <button type="button" class="btn btn-xs btn-ghost" id="session-model-close">✕</button>
        </div>
      </div>
      <div class="form-grid">
        <div class="field">
          <span class="muted">Orchestrator</span>
          <div class="provider-model-pair">
            <select id="sess-prov-orch" class="provider-select" data-model-target="sess-cls-orch">${orchProvOpts}</select>
            <select id="sess-cls-orch" class="model-select" data-provider-target="sess-prov-orch" data-custom-target="sess-cls-orch-custom">${orchOpts}</select>
          </div>
          <input id="sess-cls-orch-custom" type="text" class="hidden" placeholder="Enter exact model id" />
          <div id="sess-status-orch" class="picker-status hidden"></div>
        </div>
        <div class="field">
          <span class="muted">Coder</span>
          <div class="provider-model-pair">
            <select id="sess-prov-coder" class="provider-select" data-model-target="sess-cls-coder" data-inherit-from="sess-prov-orch">${workerProvOpts}</select>
            <select id="sess-cls-coder" class="model-select" data-provider-target="sess-prov-coder" data-custom-target="sess-cls-coder-custom">${workerOpts}</select>
          </div>
          <input id="sess-cls-coder-custom" type="text" class="hidden" placeholder="Enter exact model id" />
          <div id="sess-status-coder" class="picker-status hidden"></div>
        </div>
        ${roleOverrides('sess', ctx.overrideClasses)}
      </div>
      <div class="row-gap" style="justify-content:space-between; margin-top:8px;">
        <button type="button" class="btn btn-xs" id="session-model-reset">Reset to defaults</button>
        <div class="row-gap">
          <button type="button" class="btn btn-xs" id="session-model-save-global" title="${saveGlobalTitle}">Save as default</button>
          <button type="submit" class="btn btn-xs btn-primary">${applyLabel}</button>
        </div>
      </div>
    </form>` : '';

    const savedDraft = state.draftsByContext[ctx.contextKey] || '';
    return `<div class="composer-dock">
      <div id="${esc(opts.approvalHostId)}"></div>
      ${opts.formId === 'chat-form' ? '<div id="checklist-strip-host"></div><div id="queued-strip-host"></div><div id="drafts-strip-host"></div>' : ''}
      <div class="composer-wrap">
        ${sessEditorHtml}
        <div id="stream-status-bar" class="stream-status-bar${opts.isRunning ? '' : ' hidden'}">
          <span class="row-gap"><span class="led led-pulse"></span><span id="stream-status-text" class="mono">Generating…</span></span>
          <span class="mono muted">Press Esc to stop</span>
        </div>
        <div id="slash-popup" class="slash-popup hidden"></div>
        <div id="mention-popup" class="mention-popup hidden"></div>
        <div class="composer-toolbar">
          <div class="row-gap" style="flex-wrap:wrap;">
            <select id="chat-provider-select" class="composer-provider-select" title="Choose a provider first to list its models">${composerProvOpts}</select>
            <select id="chat-model-select" class="composer-model-select" data-custom-target="chat-model-custom" title="Select live model for ${esc(ctx.targetLabel)}">${quickModelOpts}</select>
            <input id="chat-model-custom" type="text" class="hidden mono" placeholder="model id + Enter" style="width:190px;" />
            <button type="button" class="btn btn-xs" id="chat-refresh-models-btn" title="Refresh the model list for this provider">↻</button>
            <button type="button" class="btn btn-xs btn-primary${showComposerKeyBtn ? '' : ' hidden'}" id="chat-add-key-btn" title="Configure API key for ${esc(composerProv || 'provider')}">🔑 API Key</button>
            <button type="button" class="btn btn-xs" id="chat-save-default-btn" title="Save the current models as the defaults for new chats">★ Save as default</button>
            <button type="button" class="session-model-btn mono" id="chat-session-model-btn" title="Choose the models for each role in ${esc(ctx.targetLabel)}">
              <span>⚙ Roles</span>
              ${ctx.hasOverride ? '<span class="class-badge">override</span>' : ''}
            </button>
            ${opts.extraToolbarHtml || ''}
            ${ctx.mode === 'session' && ctx.sid && state.sessionMeters[sessionKey(state.activeProjectId, ctx.sid)] ? (() => {
              const m = state.sessionMeters[sessionKey(state.activeProjectId, ctx.sid)];
              const pct = Number(m.context_pct).toFixed(1);
              const spent = Number(m.spent_usd).toFixed(4);
              const cap = m.max_budget_usd != null ? ` / $${Number(m.max_budget_usd).toFixed(2)}` : '';
              const cp = m.latest_checkpoint_id ? ` · checkpoint saved` : '';
              return `<button type="button" class="btn btn-xs meter-pill mono" id="chat-meter-pill" title="Estimated ${esc(m.est_context_tokens)} of ${esc(m.context_window)} context tokens in this chat's next request (compaction lowers it), and spend against the limit. Click to edit this chat's limits.">context ${esc(shortTokens(m.est_context_tokens))} · ${pct}% · $${spent}${esc(cap)}${esc(cp)}</button>`;
            })() : ''}
          </div>
          <div class="row-gap">
            <span class="mono muted">Enter send • Shift+Enter newline • ↑↓ history • / commands</span>
          </div>
        </div>
        ${opts.formId === 'chat-form' && state.pendingImages.length > 0 ? `<div id="composer-attachments-bar" class="composer-attachments-bar">${state.pendingImages.map((img, idx) => `<span class="composer-img-chip"><img data-blob-hash="${esc(img.blob_hash)}" src="${esc(state.blobUrlCache[img.blob_hash] || '')}" alt="${esc(img.alt || 'image')}" /><span class="mono">${esc(img.alt || img.mime_type)}</span><button type="button" class="composer-img-remove" data-remove-image="${idx}" title="Remove image">×</button></span>`).join('')}</div>` : ''}
        <div id="chat-model-status" class="${composerStatusCls}">${esc(composerStatusText)}</div>
        <form id="${esc(opts.formId)}" class="composer-input-row">
          ${opts.formId === 'chat-form' ? `<input type="file" id="composer-image-file" accept="image/png,image/jpeg,image/webp,image/gif" multiple class="hidden" /><button type="button" class="btn btn-xs" id="composer-attach-btn" title="Attach image or screenshot (PNG, JPEG, WEBP, GIF — or paste/drop)">🖼</button>` : ''}
          <textarea id="${esc(opts.inputId)}" rows="1" placeholder="${esc(opts.placeholder)}">${esc(savedDraft)}</textarea>
          <button type="button" id="${esc(opts.stopBtnId)}" class="btn btn-danger${opts.isRunning ? '' : ' hidden'}">■ Stop</button>
          <button type="submit" id="${esc(opts.sendBtnId)}" class="btn btn-primary${opts.isRunning && opts.formId !== 'chat-form' ? ' hidden' : ''}"${opts.isRunning && opts.formId === 'chat-form' ? ' title="The model reads it after its current tool call"' : ''}>${opts.isRunning && opts.formId === 'chat-form' ? 'Queue ↑' : 'Send ↑'}</button>
        </form>
      </div>
    </div>`;
  }

  function renderChatSearchBarHtml() {
    if (!state.chatSearchOpen) return '';
    return `<div id="chat-search-bar" class="chat-search-bar">
      <input id="chat-search-input" type="text" value="${esc(state.chatSearchQuery)}" placeholder="Filter messages in this chat…" autocomplete="off" />
      <span id="chat-search-count" class="mono muted" style="font-size:11.5px;"></span>
      <button type="button" class="btn btn-xs btn-ghost" id="chat-search-close">✕</button>
    </div>`;
  }

  function attachChatScrollBehavior(scrollId, inputId) {
    const scrollBox = document.getElementById(scrollId);
    const jumpBtn = document.getElementById('jump-bottom-btn');
    if (scrollBox && jumpBtn) {
      const updateJump = () => {
        const dist = scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight;
        jumpBtn.classList.toggle('hidden', dist < 120);
      };
      scrollBox.addEventListener('scroll', updateJump, { passive: true });
      updateJump();
    }
    const inp = document.getElementById(inputId);
    if (inp && inp.value) {
      inp.style.height = 'auto';
      inp.style.height = `${Math.min(inp.scrollHeight, 160)}px`;
    }
    syncComposerRunningState();
  }

  function exportActiveConversationMarkdown() {
    let title = 'epicradle-transcript';
    let events = [];
    if (state.view === 'bot' && state.activeBotSlug) {
      const slug = state.activeBotSlug;
      const detail = state.botDetailsBySlug[slug];
      title = `bot-${slug}`;
      events = (detail && detail.events) || [];
    } else {
      const s = activeSnapshot();
      const sid = activeSessionId();
      const sess = s && (s.sessions || []).find((x) => x.id === sid);
      title = (sess && sess.title) || (s && s.project && s.project.name) || 'session';
      events = sid ? (state.eventsBySession[sessionKey(state.activeProjectId, sid)] || []) : [];
    }
    const turns = buildChatTurns(events).filter((t) => t.kind === 'turn');
    if (turns.length === 0) {
      showToast('Nothing to export yet: this chat has no prompts.');
      return;
    }
    const lines = [`# ${title}\n`];
    for (const t of turns) {
      lines.push(`## User\n\n${stripBotTargetPrefix(t.user_prompt)}\n`);
      if (t.tools && t.tools.length > 0) {
        const toolList = t.tools.map((x) => `- \`${x.name}\` (${x.output && x.output.is_error ? 'error' : 'ok'})`).join('\n');
        lines.push(`### Tools\n\n${toolList}\n`);
      }
      lines.push(`## Assistant\n\n${t.assistant_text || '_No text output_'}\n`);
    }
    const slug = slugifyTitle(title) || 'epicradle-transcript';
    const blob = new Blob([lines.join('\n---\n\n')], { type: 'text/markdown;charset=utf-8' });
    download(blob, `${slug}.md`);
  }

  function download(blob, filename) {
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    showToast(`Exported ${filename}`);
  }

  function renderBotView(main) {
    const slug = state.activeBotSlug;
    const summary = (state.bots || []).find((b) => b.slug === slug) || null;
    const detail = state.botDetailsBySlug[slug] || null;
    const bot = (detail && detail.bot) || summary;
    if (!bot) {
      main.innerHTML = '<div class="view-scroll"><div class="card"><span class="muted">Loading Bot…</span></div></div>';
      return;
    }
    const sid = bot.front_desk_session_id;
    const slot = sid ? state.streamingBySession[sessionKey('__bots__', sid)] : null;
    const isRunning = Boolean((slot && slot.running) || (detail && detail.running));
    const signals = ((detail && detail.signals) || []).filter((sg) => !sg.read);
    const tasks = (detail && detail.tasks) || [];
    const boardTasks = (detail && detail.board_tasks) || ((state.boardData && state.boardData.tasks) || []).filter((t) => t.owner_bot === slug);
    const botMessages = (detail && detail.messages) || [];
    const liveProjects = state.projects || [];
    const targetProjects = (bot.project_ids && bot.project_ids.length > 0)
      ? liveProjects.filter((p) => bot.project_ids.includes(p.id))
      : liveProjects;
    let activeTargetId = targetProjects.some((p) => p.id === state.botTargetProjectId)
      ? state.botTargetProjectId
      : '';
    if (!activeTargetId && targetProjects.length === 1) {
      activeTargetId = targetProjects[0].id;
      state.botTargetProjectId = activeTargetId;
    }
    const targetProjOpts = (targetProjects.length > 1
      ? `<option value="">📁 All Projects (auto)</option>`
      : '') + targetProjects.map((p) => {
      const sel = p.id === activeTargetId ? ' selected' : '';
      return `<option value="${esc(p.id)}" title="${esc(p.path || '')}"${sel}>📁 ${esc(p.name)}</option>`;
    }).join('');
    const targetSelectHtml = targetProjects.length > 0
      ? `<select id="bot-target-project-select" title="Pin a target project for @${esc(bot.slug)} (or keep All Projects and name or link a path)">${targetProjOpts}</select>`
      : '';
    const scopeTxt = bot.project_ids && bot.project_ids.length > 0
      ? targetProjects.map((p) => p.name).join(', ') || `${bot.project_ids.length} scoped`
      : `All open projects (${liveProjects.length})`;

    const signalsHtml = signals.length === 0 ? '' : `<div class="bot-signal-banner">
      <div class="panel-header">
        <strong style="font-size:12px;">Updates that need you (${signals.length})</strong>
        <button type="button" class="btn btn-xs" id="bot-clear-signals-btn">Mark read</button>
      </div>
      ${signals.slice(-6).reverse().map((sg) => `<div class="bot-signal-row">
        <span><span class="tag ${sg.kind === 'error' ? 'tag-danger' : (sg.kind === 'needs_approval' ? 'tag-warn' : 'tag-ok')}">${esc(sg.kind)}</span> <span class="badge mono">${esc(sg.project_name)}</span> <strong>${esc(sg.title)}</strong> — <span class="muted">${esc(sg.summary)}</span></span>
        <button type="button" class="btn btn-xs" data-inspect-bot-task="${esc(sg.session_id)}" data-project-id="${esc(sg.project_id)}">Inspect ↗</button>
      </div>`).join('')}
    </div>`;

    const visibleTasks = tasks.filter((t) => t.state !== 'archived');
    const tasksHtml = visibleTasks.length === 0 ? '' : `<div class="bot-tasks-strip">
      ${visibleTasks.slice(0, 10).map((t) => {
        const cls = t.state === 'working' ? 'led-pulse' : (t.state === 'needs_approval' ? 'led-warn' : 'led-ok');
        return `<button type="button" class="bot-task-chip" data-inspect-bot-task="${esc(t.session_id)}" data-project-id="${esc(t.project_id)}" title="${esc(t.intent_summary || t.title)}">
          <span class="led ${cls}"></span>
          <span class="mono muted">${esc(t.project_name)}</span>
          <span>${esc(t.title)}</span>
          <span class="tag">${esc(t.agent_class)}</span>
        </button>`;
      }).join('')}
    </div>`;

    const unreadComms = botMessages.filter((m) => !m.read && (m.to_bot === slug || m.to_bot === 'all')).length;
    const todos = (detail && detail.todos) || [];
    const openTodos = todos.filter((t) => !t.done);
    const schedules = (detail && detail.schedules) || (state.botSchedules || []).filter((s) => s.bot_slug === slug);
    const botCanvases = (detail && detail.canvases) || (state.canvases || []).filter((c) => c.owner_bot === slug || (c.collaborators || []).includes(slug));
    const playbookStr = (detail && detail.playbook) || '';

    const subTabsHtml = `<div class="bot-subtabs">
      <button type="button" class="bot-subtab${state.botSubTab === 'chat' ? ' active' : ''}" data-bot-subtab="chat">💬 Front Desk</button>
      <button type="button" class="bot-subtab${state.botSubTab === 'tasks' ? ' active' : ''}" data-bot-subtab="tasks">☑ Tasks (${openTodos.length + boardTasks.length})</button>
      <button type="button" class="bot-subtab${state.botSubTab === 'schedules' ? ' active' : ''}" data-bot-subtab="schedules">⏱ Schedules (${schedules.length})</button>
      <button type="button" class="bot-subtab${state.botSubTab === 'canvases' ? ' active' : ''}" data-bot-subtab="canvases">◰ Canvases (${botCanvases.length})</button>
      <button type="button" class="bot-subtab${state.botSubTab === 'comms' ? ' active' : ''}" data-bot-subtab="comms">✉ Peer Comms (${botMessages.length}${unreadComms > 0 ? ` · ${unreadComms} new` : ''})</button>
      <button type="button" class="btn btn-xs" style="margin-left:auto;" data-open-board="1">Board ↗</button>
    </div>`;

    const playbookHtml = !state.playbookOpen ? '' : `<div class="playbook-drawer">
      <div class="panel-header">
        <strong style="font-size:12px;">Standing Playbook / Operating SOP (@${esc(bot.slug)})</strong>
        <div class="row-gap">
          <button type="button" class="btn btn-xs btn-primary" id="save-playbook-btn">Save Playbook</button>
          <button type="button" class="btn btn-xs btn-ghost" data-toggle-playbook="1">✕</button>
        </div>
      </div>
      <textarea id="bot-playbook-text" rows="4" placeholder="Standing SOP rules, quality thresholds, escalation guidelines, and dashboard instructions for @${esc(bot.slug)}…">${esc(playbookStr)}</textarea>
    </div>`;

    let middleBodyHtml = '';
    if (state.botSubTab === 'tasks') {
      const byId = {};
      for (const t of ((state.boardData && state.boardData.tasks) || boardTasks)) byId[t.id] = t;
      middleBodyHtml = `<div class="board-scroll">
        ${renderPersonalAgendaHtml(todos, bot.slug)}
        <div class="panel-header">
          <strong>Board tasks owned by @${esc(bot.slug)} (${boardTasks.length})</strong>
          <button type="button" class="btn btn-xs btn-primary" id="board-new-task-btn">+ Assign Task</button>
        </div>
        ${boardTasks.length === 0 ? '<div class="card"><span class="muted">No board tasks assigned to @' + esc(bot.slug) + ' yet.</span></div>' : `<div class="kanban-grid">${boardTasks.map((t) => renderBoardCardHtml(t, byId)).join('')}</div>`}
      </div>`;
    } else if (state.botSubTab === 'schedules') {
      middleBodyHtml = `<div class="board-scroll">${renderSchedulesTabHtml(schedules, bot.slug)}</div>`;
    } else if (state.botSubTab === 'canvases') {
      middleBodyHtml = renderCanvasWorkspaceHtml(botCanvases, bot.slug);
    } else if (state.botSubTab === 'comms') {
      middleBodyHtml = `<div class="board-scroll">${renderMailboxSectionHtml(botMessages, bot.slug)}</div>`;
    } else {
      middleBodyHtml = `<div class="chat-scroll-wrap">
        <div class="chat-scroll" id="bot-scroll">
          <div class="chat-inner" id="bot-messages"></div>
        </div>
        <button type="button" class="jump-bottom-btn hidden" id="jump-bottom-btn">↓ Jump to latest</button>
      </div>`;
    }

    const eff = detail && detail.effective_models;
    const effOrchShort = eff && eff.orchestrator ? eff.orchestrator.split('/').slice(-1)[0] : 'unset';
    const effWorkShort = eff && eff.worker ? eff.worker.split('/').slice(-1)[0] : 'unset';

    main.innerHTML = `<div class="chat-shell">
      <div class="chat-header">
        <div class="chat-breadcrumb">
          <strong>🤖 ${esc(bot.display_name)}</strong>
          <span class="badge mono">@${esc(bot.slug)}</span>
          <span class="muted" style="font-size:12px;">Scope: ${esc(scopeTxt)}</span>
          <span id="active-turn-pill" class="state-pill ${isRunning ? 'state-working' : 'state-ready'}">${isRunning ? '● Working' : 'Ready'}</span>
        </div>
        <div class="row-gap">
          <button type="button" class="btn btn-xs${state.chatSearchOpen ? ' active-toggle' : ''}" id="toggle-chat-search-btn" title="Search this chat">🔍 Search</button>
          <button type="button" class="btn btn-xs" id="export-chat-btn" title="Download this chat as Markdown (/export)">⬇ Export</button>
          <button type="button" class="btn btn-xs${state.playbookOpen ? ' active-toggle' : ''}" data-toggle-playbook="1" title="View/edit standing Playbook SOP injected into every turn">📖 Playbook</button>
          <button type="button" class="bot-model-pill" id="bot-routing-btn" title="Click to adjust Bot or Global model routing">Orchestrator: ${esc(effOrchShort)} · Coder: ${esc(effWorkShort)}</button>
          <button type="button" class="btn btn-xs" id="bot-wake-btn" title="Nudge Bot to triage pending board tasks &amp; unread inbox">⚡ Wake</button>
          <button type="button" class="btn btn-xs" id="bot-cleanup-btn" title="Archive finished worker chats started by this bot, in all projects">🧹 Clear Finished (${visibleTasks.length})</button>
          <button type="button" class="btn btn-xs" id="bot-edit-btn">⚙ Edit Bot</button>
          <button type="button" class="btn btn-xs" id="bot-refresh-btn">↻</button>
        </div>
      </div>
      ${state.botSubTab === 'chat' ? renderChatSearchBarHtml() : ''}
      ${subTabsHtml}
      ${playbookHtml}
      ${tasksHtml}
      ${signalsHtml}
      ${middleBodyHtml}
      ${renderComposerDockHtml({
        ctx: activeComposerContext(),
        approvalHostId: 'bot-approval-host',
        formId: 'bot-chat-form',
        inputId: 'bot-chat-input',
        stopBtnId: 'bot-stop-btn',
        sendBtnId: 'bot-send-btn',
        placeholder: `Ask @${bot.slug} to plan, delegate, or run tasks across projects… (/ for commands)`,
        isRunning,
        extraToolbarHtml: targetSelectHtml,
        showClassEditor: Boolean(state.sessionModelEditorOpen && bot.slug),
      })}
    </div>`;

    if (state.botSubTab === 'chat') {
      renderBotMessages(true);
      attachChatScrollBehavior('bot-scroll', 'bot-chat-input');
    } else {
      syncComposerRunningState();
    }
    if (state.botSubTab === 'canvases') mountActiveCanvasFrame(botCanvases);
    renderBotApprovals();
  }

  function renderPersonalAgendaHtml(todos, botSlug) {
    const boardTasks = (state.boardData && state.boardData.tasks) || [];
    const boardById = new Map(boardTasks.map((bt) => [bt.id, bt]));
    const rows = todos.map((t) => {
      const priCls = t.priority === 'urgent' ? 'tag-danger' : (t.priority === 'high' ? 'tag-warn' : '');
      const recBadge = t.recurrence && t.recurrence !== 'none' ? `<span class="badge mono">${esc(t.recurrence)}</span>` : '';
      const dueBadge = t.due_at ? `<span class="badge mono">due ${esc(t.due_at)}</span>` : '';
      const linkedTask = t.linked_board_task_id ? boardById.get(t.linked_board_task_id) : null;
      const linkedCls = linkedTask
        ? (linkedTask.column === 'done'
          ? 'tag-ok'
          : (linkedTask.column === 'failed' ? 'tag-danger' : (linkedTask.column === 'in_review' ? 'tag-warn' : 'tag-accent')))
        : 'tag-accent';
      const linkedLabel = linkedTask
        ? `Board: ${esc(t.linked_board_task_id)} (${esc(linkedTask.column)})`
        : `Board: ${esc(t.linked_board_task_id)}`;
      const linkedBtn = t.linked_board_task_id
        ? `<button type="button" class="btn btn-xs ${linkedCls} mono" data-open-board="1" title="Open on the board">${linkedLabel}</button>`
        : `<button type="button" class="btn btn-xs" data-todo-promote="${esc(t.id)}" title="Turn this into a board task for workers">↗ Promote to Board</button>`;
      return `<div class="todo-row${t.done ? ' done' : ''}">
        <label class="row-gap" style="flex:1; min-width:0; cursor:pointer;">
          <input type="checkbox" data-todo-toggle="${esc(t.id)}"${t.done ? ' checked' : ''} />
          <span class="todo-title">${esc(t.title)}</span>
          ${priCls ? `<span class="tag ${priCls}">${esc(t.priority)}</span>` : `<span class="tag">${esc(t.priority || 'normal')}</span>`}
          ${recBadge}${dueBadge}
        </label>
        <div class="row-gap">
          ${linkedBtn}
          <button type="button" class="btn btn-xs btn-ghost" data-todo-delete="${esc(t.id)}" title="Delete item">✕</button>
        </div>
      </div>`;
    }).join('');
    return `<div class="todo-panel">
      <div class="panel-header">
        <strong>Personal Agenda (@${esc(botSlug)})</strong>
        <span class="muted" style="font-size:11.5px;">Quick checklist items. Promote one to a board task when workers should do it.</span>
      </div>
      <form id="bot-todo-form" class="todo-quick-form">
        <input id="todo-new-title" type="text" placeholder="Add agenda item for @${esc(botSlug)}…" required />
        <select id="todo-new-priority">
          <option value="normal">Normal</option>
          <option value="high">High</option>
          <option value="urgent">Urgent</option>
          <option value="low">Low</option>
        </select>
        <select id="todo-new-recurrence">
          <option value="none">One-off</option>
          <option value="daily">Daily</option>
          <option value="weekly">Weekly</option>
        </select>
        <input id="todo-new-due" type="text" placeholder="Due (optional)" />
        <button type="submit" class="btn btn-xs btn-primary">+ Add</button>
      </form>
      ${todos.length === 0 ? '<span class="muted" style="font-size:12px;">No personal agenda items yet.</span>' : rows}
    </div>`;
  }

  function renderSchedulesTabHtml(schedules, botSlug) {
    const cards = schedules.map((s) => {
      const trig = s.trigger || {};
      const trigLabel = trig.type === 'cron'
        ? `cron(${trig.expr} @ ${trig.timezone})`
        : (trig.type === 'interval'
          ? `every(${trig.interval_secs}s)`
          : (trig.type === 'swarm_event'
            ? `event(${trig.event})`
            : `webhook(${trig.source}${trig.has_secret ? ', hmac' : ''})`));
      const runs = (s.run_history || []).slice(-5).reverse();
      const runsHtml = runs.length === 0 ? '' : `<div class="schedule-runs">
        ${runs.map((r) => `<div class="schedule-run-row">
          <span>
            <span class="tag ${r.skipped_zero_token ? 'tag-ok' : (r.outcome === 'error' ? 'tag-danger' : 'tag-accent')}">${esc(r.skipped_zero_token ? '0-token skip' : r.outcome)}</span>
            <span class="mono muted">[${esc(r.triggered_by)}]</span>
            <span>${esc(r.summary)}</span>
          </span>
          <span class="mono muted">${esc(r.timestamp || '')}</span>
        </div>`).join('')}
      </div>`;
      const webhookHint = trig.type === 'webhook'
        ? `<div class="muted mono" style="font-size:11px;">Webhook POST: /api/bots/${esc(botSlug)}/webhooks/${esc(s.slug)}</div>`
        : '';
      return `<div class="schedule-card">
        <div class="panel-header">
          <div class="row-gap">
            <strong>${esc(s.title)}</strong>
            <span class="badge mono">${esc(s.slug)}</span>
            <span class="tag tag-accent mono">${esc(trigLabel)}</span>
            ${s.predicate_command ? '<span class="tag tag-ok">Tier-1 Zero-Token</span>' : ''}
            <span class="tag">${esc(s.attention || 'digest')}</span>
            <span class="tag ${s.enabled ? 'tag-ok' : 'tag-warn'}">${s.enabled ? 'active' : 'paused'}</span>
          </div>
          <div class="row-gap">
            <button type="button" class="btn btn-xs btn-primary" data-sched-tick="${esc(s.id)}">▶ Run Now</button>
            <button type="button" class="btn btn-xs" data-sched-toggle="${esc(s.id)}" data-sched-enabled="${s.enabled ? '1' : '0'}">${s.enabled ? 'Pause' : 'Resume'}</button>
            <button type="button" class="btn btn-xs btn-ghost" data-sched-delete="${esc(s.id)}">✕</button>
          </div>
        </div>
        ${s.predicate_command ? `<div class="mono muted" style="font-size:11.5px;">Predicate: <code>${esc(s.predicate_command)}</code></div>` : ''}
        ${webhookHint}
        <div class="muted" style="font-size:12px;">${esc(s.prompt_template)}</div>
        <div class="muted mono" style="font-size:11px;">Next run: ${esc(s.next_run_at || 'event / manual')} · Last run: ${esc(s.last_run_at || 'never')}</div>
        ${runsHtml}
      </div>`;
    }).join('');
    return `<div class="panel-header" style="margin-bottom:10px;">
      <div>
        <strong>Cross-Project Automations &amp; Schedules (@${esc(botSlug)})</strong>
        <div class="muted" style="font-size:12px;">2-tier checks skip the LLM cleanly when Tier-1 state is unchanged.</div>
      </div>
      <button type="button" class="btn btn-xs btn-primary" id="open-schedule-modal-btn">+ New Schedule</button>
    </div>
    ${schedules.length === 0 ? '<div class="card"><span class="muted">No schedules configured for @' + esc(botSlug) + ' yet.</span></div>' : `<div class="panel-list">${cards}</div>`}`;
  }

  function renderCanvasWorkspaceHtml(canvases, contextBotSlug) {
    const selected = canvases.find((c) => c.slug === state.activeCanvasSlug) || canvases[0] || null;
    if (selected && state.activeCanvasSlug !== selected.slug) {
      state.activeCanvasSlug = selected.slug;
    }
    const detail = (state.activeCanvasDetail && selected && state.activeCanvasDetail.slug === selected.slug)
      ? state.activeCanvasDetail
      : selected;
    const ownerForNew = contextBotSlug || state.activeBotSlug || 'lead';
    const listHtml = canvases.map((c) => {
      const act = selected && c.slug === selected.slug;
      return `<button type="button" class="canvas-list-item${act ? ' active' : ''}" data-select-canvas="${esc(c.slug)}">
        <div class="panel-header">
          <strong style="font-size:12.5px;">${c.pinned ? '📌 ' : ''}${esc(c.title)}</strong>
          <span class="badge mono">v${esc(c.version)}</span>
        </div>
        <div class="mono muted" style="font-size:11px;">@${esc(c.owner_bot)} · ${esc(c.slug)}</div>
      </button>`;
    }).join('') || '<div class="muted" style="font-size:12px; padding:4px;">No canvases yet.</div>';

    let stageHtml = '';
    if (!detail) {
      stageHtml = `<div class="board-scroll">
        <div class="empty-state" style="padding:36px 16px;">
          <div style="font-size:32px;">◰</div>
          <strong>Blank Living Canvases</strong>
          <p class="muted" style="max-width:460px;">Ask <code>@${esc(ownerForNew)}</code> to author a reactive dashboard powered by live <code>window.epicradle</code> bindings, or create a blank custom HTML/JS canvas.</p>
          <div class="row-gap">
            <button type="button" class="btn btn-primary" data-canvas-ask-build="${esc(ownerForNew)}">✦ Ask @${esc(ownerForNew)} to Build Live Dashboard</button>
            <button type="button" class="btn" data-open-canvas-modal="1">+ Blank Canvas</button>
          </div>
        </div>
      </div>`;
    } else if (detail.html === undefined) {
      stageHtml = `<div class="board-scroll">
        <div class="empty-state" style="padding:36px 16px;">
          <span class="muted">Loading Living Canvas…</span>
        </div>
      </div>`;
    } else {
      const revs = Array.isArray(detail.revisions) ? detail.revisions : [];
      const revOpts = revs.map((r) => `<option value="${esc(r.version)}"${Number(r.version) === Number(detail.version) ? ' selected' : ''}>v${esc(r.version)} (${esc(r.updated_by)})${r.summary ? ' · ' + esc(r.summary) : ''}</option>`).join('');
      const errBanner = state.canvasError
        ? `<div class="canvas-error-bar"><span>Canvas runtime error: ${esc(state.canvasError)}</span><button type="button" class="btn btn-xs" id="canvas-dismiss-err">✕</button></div>`
        : '';
      let bodyPane = '';
      if (state.canvasEditMode === 'source') {
        bodyPane = `<div class="canvas-editor-pane">
          <div class="panel-header">
            <strong style="font-size:12.5px;">HTML / Inline Script Source (CSP-Sandboxed)</strong>
            <button type="button" class="btn btn-xs btn-primary" id="canvas-save-source-btn">Save Source (New Revision)</button>
          </div>
          <textarea id="canvas-source-editor" class="canvas-code-area">${esc(detail.html || '')}</textarea>
        </div>`;
      } else if (state.canvasEditMode === 'data') {
        bodyPane = `<div class="canvas-editor-pane">
          <div class="panel-header">
            <strong style="font-size:12.5px;">Live Structured Data JSON (<code>window.epicradle.data</code>)</strong>
            <button type="button" class="btn btn-xs btn-primary" id="canvas-save-data-btn">Push Live Data</button>
          </div>
          <textarea id="canvas-data-editor" class="canvas-code-area">${esc(JSON.stringify(detail.data || {}, null, 2))}</textarea>
        </div>`;
      } else {
        bodyPane = `<div class="canvas-iframe-wrap">
          ${errBanner}
          <iframe id="canvas-sandbox-iframe" class="canvas-iframe" src="/assets/canvas-sandbox.html" sandbox="allow-scripts" title="${esc(detail.title)}"></iframe>
        </div>`;
      }
      stageHtml = `<div class="canvas-toolbar">
        <div class="row-gap">
          <strong>${esc(detail.title)}</strong>
          <span class="badge mono">@${esc(detail.owner_bot)}</span>
          <span class="tag tag-accent mono">v${esc(detail.version)}</span>
          <div class="pill-group">
            <button type="button" class="pill${state.canvasEditMode === 'preview' ? ' active' : ''}" data-canvas-mode="preview">Live Preview</button>
            <button type="button" class="pill${state.canvasEditMode === 'source' ? ' active' : ''}" data-canvas-mode="source">HTML Source</button>
            <button type="button" class="pill${state.canvasEditMode === 'data' ? ' active' : ''}" data-canvas-mode="data">Data JSON</button>
          </div>
        </div>
        <div class="row-gap">
          ${revs.length > 0 ? `<select id="canvas-rev-select">${revOpts}</select><button type="button" class="btn btn-xs" id="canvas-rollback-btn">↺ Rollback</button>` : ''}
          <button type="button" class="btn btn-xs" id="canvas-pin-btn">${detail.pinned ? '📌 Pinned' : 'Pin'}</button>
          <button type="button" class="btn btn-xs" id="canvas-export-btn">⬇ Export HTML</button>
          <button type="button" class="btn btn-xs btn-danger" id="canvas-delete-btn">Delete</button>
        </div>
      </div>
      ${bodyPane}`;
    }

    return `<div class="canvas-shell">
      <aside class="canvas-sidebar">
        <div class="panel-header">
          <strong style="font-size:12px;">CANVASES</strong>
          <button type="button" class="btn btn-xs btn-primary" data-open-canvas-modal="1">+ New</button>
        </div>
        <button type="button" class="btn btn-xs" data-canvas-ask-build="${esc(ownerForNew)}">✦ Ask @${esc(ownerForNew)} to Build</button>
        ${listHtml}
      </aside>
      <section class="canvas-stage">${stageHtml}</section>
    </div>`;
  }

  function renderCanvasesView(main) {
    const allCanvases = state.canvases || [];
    main.innerHTML = `<div class="board-shell">
      <div class="board-header">
        <div class="row-gap">
          <strong style="font-size:15px;">◰ Living Canvases Hub</strong>
          <span class="badge mono">${allCanvases.length} canvas(es)</span>
        </div>
        <div class="row-gap">
          <button type="button" class="btn btn-xs btn-primary" data-open-canvas-modal="1">+ Blank Canvas</button>
          <button type="button" class="btn btn-xs" id="canvases-refresh-btn">↻</button>
        </div>
      </div>
      ${renderCanvasWorkspaceHtml(allCanvases, state.activeBotSlug || 'lead')}
    </div>`;
    mountActiveCanvasFrame(allCanvases);
  }

  function mountActiveCanvasFrame(canvases) {
    const selected = canvases.find((c) => c.slug === state.activeCanvasSlug) || canvases[0] || null;
    if (!selected) {
      state.canvasIframe = null;
      return;
    }
    if (!state.activeCanvasDetail || state.activeCanvasDetail.slug !== selected.slug || state.activeCanvasDetail.html === undefined) {
      state.canvasIframe = null;
      loadCanvasDetail(selected.slug, null, false);
      return;
    }
    if (state.canvasEditMode !== 'preview') {
      state.canvasIframe = null;
      return;
    }
    const frame = document.getElementById('canvas-sandbox-iframe');
    state.canvasIframe = frame || null;
  }

  function renderBotMessages(forceScrollBottom = false) {
    const host = document.getElementById('bot-messages');
    const scrollBox = document.getElementById('bot-scroll');
    const slug = state.activeBotSlug;
    const detail = slug ? state.botDetailsBySlug[slug] : null;
    const summary = slug ? (state.bots || []).find((b) => b.slug === slug) : null;
    const bot = (detail && detail.bot) || summary;
    if (!host || !bot) return;

    const wasNearBottom = forceScrollBottom || !scrollBox
      || (scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight) < 100;

    const events = (detail && detail.events) || [];
    const slot = bot.front_desk_session_id
      ? state.streamingBySession[sessionKey('__bots__', bot.front_desk_session_id)]
      : null;
    const turns = buildChatTurns(events);
    if (turns.length === 0 && !(slot && (slot.running || slot.prompt))) {
      const s = activeSnapshot();
      const eff = detail && detail.effective_models;
      const effOrch = (eff && eff.orchestrator) || (s && ((s.model_classes && s.model_classes.orchestrator) || s.model_name)) || '';
      const setupCta = effOrch
        ? `<div class="starter-grid">
            <button type="button" class="starter-card" data-bot-starter="Inspect my open project(s) with parallel lite reconnaissance workers, build a Kanban dependency DAG via board_create_tasks (with acceptance criteria & review_required on code changes), and propose an execution plan."><strong>⚡ Plan &amp; Fan Out Feature DAG</strong><span class="muted">Decompose work into parallel wave tasks + convergence review</span></button>
            <button type="button" class="starter-card" data-bot-starter="Dispatch fast lite workers across all open projects to check architecture, tests, lint posture, and open risks. Surface a concise prioritized report."><strong>🔍 Cross-Repo Health &amp; TDD Audit</strong><span class="muted">Scan all scoped repos in parallel and report high-signal findings</span></button>
            <button type="button" class="starter-card" data-bot-starter="Review current Swarm Board tasks and peer mailbox messages via board_list and bot_inbox, check any blocked or in-review items, and advance unblocked work."><strong>▦ Review Swarm Board &amp; Inbox</strong><span class="muted">Check pending reviews, peer handoffs, and Ready wave tasks</span></button>
            <button type="button" class="starter-card" data-open-board="1"><strong>📊 Open the board</strong><span class="muted">Inspect task dependencies, live workers, and Bot-to-Bot mailbox</span></button>
          </div>`
        : `<div class="bot-setup-cta">
            <strong>⚠ No Model Configured Yet</strong>
            <span class="muted" style="font-size:12.5px; text-align:center;">Select your provider &amp; discover available models (or paste an API key) to enable @${esc(bot.slug)} and background workers.</span>
            <button type="button" class="btn btn-primary" id="bot-empty-open-settings">⚙ Configure Provider &amp; Models</button>
          </div>`;
      host.innerHTML = `<div class="empty-dashboard">
        <div class="row-gap" style="justify-content:center;">
          <span class="tag tag-accent">@${esc(bot.slug)}</span>
          <span class="tag">Cross-Project Bot</span>
        </div>
        <h1>${esc(bot.display_name)}</h1>
        <p class="muted" style="max-width:560px;margin:0;">${esc(bot.role)}</p>
        ${setupCta}
      </div>`;
      return;
    }
    const q = state.chatSearchOpen ? state.chatSearchQuery.trim().toLowerCase() : '';
    const rendered = renderTurnsAndStreamHtml(turns, slot, { mode: 'bot', allowFork: false, searchQuery: q });
    host.innerHTML = rendered.html;
    hydrateImageBlobs(host);
    const countEl = document.getElementById('chat-search-count');
    if (countEl) countEl.textContent = q ? `${rendered.matchCount} match(es)` : '';
    if (scrollBox && wasNearBottom && !state.editingTurn) {
      scrollBox.scrollTop = scrollBox.scrollHeight;
    }
    const jumpBtn = document.getElementById('jump-bottom-btn');
    if (scrollBox && jumpBtn) {
      const dist = scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight;
      jumpBtn.classList.toggle('hidden', dist < 120);
    }
  }

  function renderBotApprovals() {
    const host = document.getElementById('bot-approval-host');
    if (!host) return;
    const slug = state.activeBotSlug;
    const detail = slug ? state.botDetailsBySlug[slug] : null;
    const combined = [
      ...(state.botApprovals || []).map((a) => Object.assign({}, a, { project_id: '__bots__', project_name: `@${slug || 'bot'}` })),
      ...((detail && detail.worker_approvals) || []),
    ];
    host.innerHTML = renderApprovalListHtml(combined, '__bots__');
  }

  function renderChatShell(main, s) {
    const sessions = s.sessions || [];
    const sid = activeSessionId();
    const crew = s.crewmates || [];
    const crewOpts = `<option value="">Workspace Agent</option>` + crew.map((c) => {
      const sel = c.slug === state.selectedCrewmateSlug ? ' selected' : '';
      return `<option value="${esc(c.slug)}"${sel}>@${esc(c.slug)} (${esc(c.display_name)})</option>`;
    }).join('');

    const isRunning = Boolean(activeStreamInfo()?.running);
    const activeSess = sessions.find((ss) => ss.id === sid) || null;
    const boardItem = sid && Array.isArray(s.session_board)
      ? s.session_board.find((i) => i.session.id === sid)
      : null;
    const activePill = boardItem ? formatSessionStatePill(boardItem) : null;

    const chatHeaderHtml = `<div class="chat-header">
      <div class="chat-breadcrumb">
        <span class="chat-crumb-project" title="Project folder: ${esc(s.project.path)}">📁 ${esc(s.project.name)}</span>
        <span class="chat-crumb-sep">/</span>
        <span class="chat-crumb-session" title="${esc(activeSess ? 'Chat id: ' + activeSess.id : 'No chat yet: type a prompt to start one')}">💬 ${esc(activeSess ? activeSess.title : 'New chat')}</span>
        ${activePill ? `<span id="active-turn-pill" class="state-pill ${activePill.cls}">${esc(activePill.txt)}</span>` : ''}
      </div>
      <div class="row-gap">
        <button type="button" class="btn btn-xs${state.chatSearchOpen ? ' active-toggle' : ''}" id="toggle-chat-search-btn" title="Search this chat">🔍 Search</button>
        <button type="button" class="btn btn-xs" id="export-chat-btn" title="Download this chat as Markdown (/export)">⬇ Export</button>
        ${activeSess ? `<button type="button" class="btn btn-xs" id="chat-rename-btn" title="Rename this chat">✎ Rename</button>` : ''}
        <button type="button" class="btn btn-xs" data-prompt-step="-1" title="Previous prompt (Alt+↑)" aria-label="Previous prompt">↑</button>
        <button type="button" class="btn btn-xs" data-project-command="/prompts" title="Find a prompt (Ctrl+P)">Prompts</button>
        <button type="button" class="btn btn-xs" data-prompt-step="1" title="Next prompt (Alt+↓)" aria-label="Next prompt">↓</button>
        <button type="button" class="btn btn-xs" data-project-command="/swarm">Workers</button>
        <button type="button" class="btn btn-xs" data-project-command="/mermaid">Diagrams</button>
        <button type="button" class="btn btn-xs" data-project-command="/resume">Resume</button>
        <button type="button" class="btn btn-xs" id="chat-new-btn" title="Start a new chat (/new). This chat stays in history. To clear only the draft, press Ctrl+U.">New chat</button>
        <button type="button" class="btn btn-xs" id="chat-rewind-btn" title="Restore files and branch the chat before a prompt">↩ Rewind</button>
      </div>
    </div>`;

    main.innerHTML = `<div class="chat-shell">
      ${chatHeaderHtml}
      ${renderChatSearchBarHtml()}
      <div class="chat-scroll-wrap">
        <div class="chat-scroll" id="chat-scroll">
          <div class="chat-inner" id="chat-messages"></div>
        </div>
        <button type="button" class="jump-bottom-btn hidden" id="jump-bottom-btn">↓ Jump to latest</button>
      </div>
      ${renderComposerDockHtml({
        ctx: activeComposerContext(),
        approvalHostId: 'approval-banner-host',
        formId: 'chat-form',
        inputId: 'chat-input',
        stopBtnId: 'chat-stop-btn',
        sendBtnId: 'chat-send-btn',
        placeholder: `Ask epiCradle to inspect, edit, or run checks in ${s.project.name}… (/ for commands)`,
        isRunning,
        extraToolbarHtml: `<select id="chat-crew-select" title="Target Crewmate Front Desk">${crewOpts}</select>`,
        showClassEditor: Boolean(state.sessionModelEditorOpen && sid),
      })}
    </div>`;

    renderChatMessages(true);
    attachChatScrollBehavior('chat-scroll', 'chat-input');
    renderApprovalBanner();
  }

  let copyPayloadSeq = 0;
  function renderTurnsAndStreamHtml(turns, slot, opts = {}) {
    state.codeCopyRegistry = {};
    const mode = opts.mode || 'chat';
    const allowFork = Boolean(opts.allowFork);
    const q = String(opts.searchQuery || '').trim().toLowerCase();
    const parts = [];
    let matchCount = 0;
    const lastTurn = turns.filter((t) => t.kind === 'turn').at(-1);

    for (const item of turns) {
      if (item.kind === 'notice') {
        if (q && !(`${item.title} ${item.body}`).toLowerCase().includes(q)) continue;
        if (q) matchCount += 1;
        const noticeActions = item.actions && item.actions.length
          ? `<div class="row-gap" style="margin-top:4px;">${outcomeButtonsHtml(item.actions, { last: false })}</div>` : '';
        parts.push(`<div class="msg-system"><strong class="${item.isError ? 'error-text' : ''}">${esc(item.title)}</strong>: ${esc(item.body)}${noticeActions}</div>`);
        continue;
      }

      const cleanPrompt = mode === 'bot' ? stripBotTargetPrefix(item.user_prompt) : item.user_prompt;
      const turnText = `${cleanPrompt}\n${item.assistant_text || ''}`.toLowerCase();
      if (q && !turnText.includes(q)) continue;
      if (q) matchCount += 1;
      const hitCls = q ? ' msg-search-hit' : '';

      const isEditingThis = Boolean(
        state.editingTurn
        && state.editingTurn.mode === mode
        && state.editingTurn.seq === item.start_seq
      );

      const userCopyId = `cp-${++copyPayloadSeq}`;
      state.codeCopyRegistry[userCopyId] = cleanPrompt;

      if (isEditingThis) {
        const sid = activeSessionId();
        const prevKey = `${sid}:${item.start_seq}`;
        const preview = state.rewindPreviews[prevKey];
        const restoreChecked = state.editingTurn.restoreCode !== undefined
          ? Boolean(state.editingTurn.restoreCode)
          : Boolean(preview && preview.has_changes);
        const filesCount = preview && Array.isArray(preview.changed_files) ? preview.changed_files.length : 0;
        const previewHtml = preview
          ? (preview.has_changes
            ? `<div class="rewind-preview-bar">
                <label class="settings-check-label">
                  <input type="checkbox" id="msg-edit-restore-code"${restoreChecked ? ' checked' : ''} />
                  <span>Also restore files (${filesCount} file${filesCount === 1 ? '' : 's'})</span>
                </label>
                <span class="mono muted" style="font-size:11px;">${esc(preview.summary || '')}</span>
                ${preview.diff_preview ? `<details class="approval-preview"><summary>Preview the file changes a rewind would undo</summary><pre class="code-box approval-preview-code">${esc(preview.diff_preview)}</pre></details>` : ''}
              </div>`
            : `<div class="mono muted" style="font-size:11px;">Files already match the checkpoint at #${esc(item.start_seq)} (nothing to restore)</div>`)
          : `<div class="mono muted" style="font-size:11px;">Checking file changes since #${esc(item.start_seq)}…</div>`;
        parts.push(`<div class="msg-row${hitCls}">
          <form class="msg-edit-box" data-edit-submit-seq="${esc(item.start_seq)}">
            <div class="section-head" style="margin-bottom:0;"><span>EDIT PROMPT AND BRANCH THE CHAT FROM HERE</span><span class="mono muted">#${esc(item.start_seq)}</span></div>
            <textarea id="msg-edit-textarea" class="msg-edit-textarea">${esc(state.editingTurn.draft ?? cleanPrompt)}</textarea>
            ${mode === 'chat' ? previewHtml : ''}
            <div class="row-gap" style="justify-content:space-between;">
              <span class="mono muted" style="font-size:11px;">Enter Save &amp; Re-run • Shift+Enter newline • Esc cancel</span>
              <div class="row-gap">
                <button type="button" class="btn btn-xs" id="msg-edit-cancel">Cancel</button>
                <button type="submit" class="btn btn-xs btn-primary">Save &amp; Re-run ↑</button>
              </div>
            </div>
          </form>
        </div>`);
      } else {
        const imgsHtml = Array.isArray(item.images) && item.images.length > 0
          ? `<div class="msg-images">${item.images.map((im) => `<img class="msg-image-thumb" data-blob-hash="${esc(im.blob_hash)}" src="${esc(state.blobUrlCache[im.blob_hash] || '')}" alt="${esc(im.alt || 'image')}" />`).join('')}</div>`
          : '';
        parts.push(`<div class="msg-row${hitCls}">
          <div class="msg-user-wrap" data-prompt-seq="${esc(item.start_seq)}">
            <div class="msg-user">${esc(cleanPrompt)}${imgsHtml}</div>
            <div class="msg-actions">
              <button type="button" class="msg-action-btn" data-edit-turn-seq="${esc(item.start_seq)}" title="Edit this prompt and branch the chat from here">✎ Edit</button>
              <button type="button" class="msg-action-btn" data-copy-code="${userCopyId}" title="Copy message">📋 Copy</button>
            </div>
          </div>
        </div>`);
      }

      const toolHtml = workerLinks(item.workers, mode) + renderToolCards(item.tools);
      const thinkHtml = item.thinking
        ? `<details class="thinking-box"><summary>Reasoning trace</summary><div>${esc(item.thinking)}</div></details>`
        : '';
      const wasStopped = String(item.finish_reason || '').toLowerCase() === 'cancelled';
      const replyHtml = item.assistant_text
        ? formatMarkdown(item.assistant_text)
        : (wasStopped ? '<span class="muted">Stopped before output.</span>' : '<span class="muted">Completed.</span>');

      const asstCopyId = `cp-${++copyPayloadSeq}`;
      state.codeCopyRegistry[asstCopyId] = item.assistant_text || '';
      const regenCopyId = `cp-${++copyPayloadSeq}`;
      state.codeCopyRegistry[regenCopyId] = cleanPrompt;

      const metaBits = [];
      const clock = formatEventClock(item.timestamp);
      if (clock) metaBits.push(`<span>${esc(clock)}</span>`);
      const cacheRead = item.usage?.cache_read_tokens || 0;
      const totalIn = (item.usage?.input_tokens || 0) + cacheRead + (item.usage?.cache_write_tokens || 0);
      const totalOut = item.usage?.output_tokens || 0;
      if (item.usageIncomplete) {
        metaBits.push('<span>Usage incomplete</span>');
      } else if (totalIn + totalOut > 0) {
        const cachePct = totalIn > 0 && cacheRead > 0 ? ` (${Math.round((cacheRead / totalIn) * 100)}% cached)` : '';
        metaBits.push(`<span class="mono">${esc(totalIn)}→${esc(totalOut)} tok${esc(cachePct)}</span>`);
      }
      if (item.cost_usd > 0) {
        metaBits.push(`<span class="mono">$${item.cost_usd.toFixed(4)}</span>`);
      }
      if (wasStopped) {
        metaBits.push(`<span class="tag msg-stopped-badge">Stopped</span>`);
      }

      parts.push(`<div class="msg-row msg-assistant${hitCls}">
        ${thinkHtml}${toolHtml}${queuedReadsHtml(item.queued_reads)}
        <div class="reply-body">${replyHtml}</div>
        ${(() => {
          const outcome = turnOutcomeNotice(item.finish_reason);
          return outcome ? `<div class="msg-system turn-outcome" role="status">${esc(outcome.text)}
            <div class="row-gap" style="margin-top:4px;">${outcomeButtonsHtml(outcome.actions, { last: item === lastTurn })}</div></div>` : '';
        })()}
        <div class="msg-footer">
          <div class="row-gap">${metaBits.join('<span>·</span>') || '<span class="mono muted">turn #' + esc(item.start_seq) + '</span>'}</div>
          <div class="msg-actions" style="opacity:1;">
            ${item.assistant_text ? `<button type="button" class="msg-action-btn" data-copy-code="${asstCopyId}" title="Copy response">📋 Copy</button>
            <button type="button" class="msg-action-btn" data-copy-selection title="Select part of this reply, then copy">Copy selection</button>` : ''}
            <button type="button" class="msg-action-btn" data-regen-turn-seq="${esc(item.start_seq)}" data-regen-code="${regenCopyId}" title="Regenerate response from this turn">↻ Regenerate</button>
            ${allowFork && item.end_seq > 0 ? `<button type="button" class="msg-action-btn" data-fork-turn-seq="${esc(item.end_seq)}" title="Fork: branch the chat here without touching files">⑂ Fork</button>` : ''}
            ${allowFork && item.start_seq > 0 ? `<button type="button" class="msg-action-btn" data-fork-approaches-seq="${esc(item.start_seq)}" title="Try several approaches in parallel, each in its own worktree, starting here">⚡ Compete</button>` : ''}
          </div>
        </div>
      </div>`);
    }

    if (slot && (slot.running || slot.text || slot.thinking || slot.tools.length > 0)) {
      const alreadyPersisted = turns.some((t) => t.kind === 'turn' && t.user_prompt === slot.prompt && !slot.running);
      if (!alreadyPersisted) {
        if (slot.prompt && !turns.some((t) => t.kind === 'turn' && t.user_prompt === slot.prompt)) {
          const liveUserPrompt = mode === 'bot' ? stripBotTargetPrefix(slot.prompt) : slot.prompt;
          parts.push(`<div class="msg-row"><div class="msg-user">${esc(liveUserPrompt)}</div></div>`);
        }
        const liveThink = slot.thinking
          ? `<details class="thinking-box" open><summary>Thinking…</summary><div>${esc(slot.thinking)}</div></details>`
          : '';
        const workers = (slot.workers || []).filter(w => !turns.some(t => t.workers?.some(saved => saved.child_session_id === w.child_session_id)));
        const liveTools = workerLinks(workers, mode) + renderToolCards(slot.tools);
        const savedTurn = turns.find((t) => t.kind === 'turn' && t.user_prompt === slot.prompt);
        const liveReads = (slot.queuedReads || []).filter((t) => !(savedTurn && (savedTurn.queued_reads || []).includes(t)));
        const liveText = slot.text
          ? formatMarkdown(slot.text)
          : `<span class="muted">${slot.stopping ? 'Stopping generation…' : 'Streaming response…'}</span>`;
        parts.push(`<div class="msg-row msg-assistant">${liveThink}${liveTools}${queuedReadsHtml(liveReads)}<div>${liveText}</div></div>`);
      }
    }
    return { html: parts.join(''), matchCount };
  }

  function renderApprovalBodyHtml(ap, opts = {}) {
    if (!ap) return '';
    const compact = Boolean(opts.compact);
    const intentHtml = ap.intent
      ? `<div class="approval-intent">${esc(ap.intent)}</div>`
      : '';
    const showReason = Boolean(ap.reason && (!ap.intent || ap.reason !== ap.intent));
    const reasonHtml = showReason
      ? `<div class="mono muted" style="font-size:${compact ? '11px' : '12px'};">${esc(ap.reason)}</div>`
      : '';
    const expandByDefault = !compact && (ap.tool_name === 'run_harness_script' || ap.risk === 'high');
    const summaryLabel = ap.tool_name === 'run_harness_script'
      ? 'Inspect the script and its arguments'
      : (ap.tool_name === 'shell' ? 'Inspect the command' : 'Inspect details');
    const detailHtml = ap.detail
      ? `<details class="approval-preview"${expandByDefault ? ' open' : ''}>
          <summary>${esc(summaryLabel)}</summary>
          <pre class="code-box approval-preview-code">${esc(ap.detail)}</pre>
        </details>`
      : '';
    return `${intentHtml}${reasonHtml}${detailHtml}`;
  }

  function sortApprovalsFifo(list) {
    return (list || []).slice().sort((a, b) => {
      const ta = Number((a && a.requested_at_ms) || 0);
      const tb = Number((b && b.requested_at_ms) || 0);
      if (ta !== tb) return ta - tb;
      return String((a && a.call_id) || '').localeCompare(String((b && b.call_id) || ''));
    });
  }

  function renderApprovalListHtml(list, approveProject) {
    const sorted = sortApprovalsFifo(list);
    if (sorted.length === 0) {
      if (state.focusedApprovalCallId) state.focusedApprovalCallId = null;
      return '';
    }
    let idx = state.focusedApprovalCallId
      ? sorted.findIndex((x) => x.call_id === state.focusedApprovalCallId)
      : -1;
    if (idx < 0) {
      idx = 0;
      state.focusedApprovalCallId = sorted[0].call_id;
    }
    const ap = sorted[idx];
    const targetPid = ap.project_id || approveProject || '';
    const lookupPid = targetPid && targetPid !== '__bots__' ? targetPid : state.activeProjectId;
    const projAttr = targetPid ? ` data-approve-project="${esc(targetPid)}"` : '';
    const projObj = lookupPid ? (state.projects || []).find((p) => p.id === lookupPid) : null;
    const isUntrusted = ap.repo_trusted === false || Boolean(projObj && projObj.repo_trusted === false);
    const originBadge = ap.project_name || ap.task_title
      ? `<span class="badge mono">${esc(ap.project_name || targetPid)}${ap.task_title ? ` · ${esc(ap.task_title)}` : ''}</span>`
      : '';
    const queueNavHtml = sorted.length > 1
      ? `<div class="approval-queue-nav">
          <button type="button" class="btn btn-xs btn-ghost" data-approval-nav="prev" title="Previous pending approval">◀</button>
          <span class="mono muted">${idx + 1} of ${sorted.length}</span>
          <button type="button" class="btn btn-xs btn-ghost" data-approval-nav="next" title="Next pending approval">▶</button>
        </div>`
      : `<span class="mono muted">1 pending</span>`;
    const nextAp = sorted.length > 1 ? sorted[(idx + 1) % sorted.length] : null;
    const nextHintHtml = nextAp
      ? `<div class="approval-next-hint muted">Next: ${esc(nextAp.tool_name)}${nextAp.project_name ? ` in ${esc(nextAp.project_name)}` : ''}</div>`
      : '';
    if (ap.question) {
      return renderQuestionCardHtml(ap, { projectId: targetPid || state.activeProjectId, originBadge, queueNavHtml, nextHintHtml });
    }
    const trustBtn = isUntrusted && lookupPid && lookupPid !== '__bots__'
      ? `<button type="button" class="btn btn-xs" data-trust-project="${esc(lookupPid)}" data-trust-name="${esc(ap.project_name || (projObj && projObj.name) || lookupPid)}" title="Trust this workspace to enable scripts, LSP, MCP, Auto mode and detected cache writes">🔓 Trust ${esc(ap.project_name || (projObj && projObj.name) || 'workspace')}</button>`
      : '';

    return `<div class="approval-banner">
      <div class="panel-header">
        <div>
          <span class="tag tag-warn">APPROVAL REQUIRED (${esc(ap.risk)})</span>
          <strong> ${esc(ap.tool_name)}</strong>
          ${originBadge}
        </div>
        ${queueNavHtml}
      </div>
      ${ap.project_path ? `<div class="mono muted" style="font-size:11px;">📁 ${esc(ap.project_path)}</div>` : ''}
      ${renderApprovalBodyHtml(ap)}
      <div class="row-gap" style="flex-wrap:wrap;">
        ${approvalAllowButtons(ap, targetPid)}
        <button type="button" class="btn btn-danger" data-approve-call="${esc(ap.call_id)}" data-decision="deny"${projAttr}>Deny</button>
         <button type="button" class="btn btn-danger" data-approve-call="${esc(ap.call_id)}" data-decision="deny" data-deny-reason="1"${projAttr} title="Deny, and tell the model why">Deny with reason…</button>
        ${trustBtn}
      </div>
      ${nextHintHtml}
    </div>`;
  }

  function renderChatMessages(forceScrollBottom = false) {
    const host = document.getElementById('chat-messages');
    const scrollBox = document.getElementById('chat-scroll');
    const s = activeSnapshot();
    if (!host || !s) return;
    renderChecklistStrip();
    renderQueuedStrip();
    renderDraftsStrip();

    const wasNearBottom = forceScrollBottom || !scrollBox
      || (scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight) < 100;

    const pid = state.activeProjectId;
    const sid = activeSessionId();
    const events = sid ? (state.eventsBySession[sessionKey(pid, sid)] || []) : [];
    const turns = buildChatTurns(events);
    const slot = sid ? state.streamingBySession[sessionKey(pid, sid)] : null;

    if (turns.length === 0 && !(slot && (slot.running || slot.prompt))) {
      const configuredModel = configuredSessionModel(activeSessionObj(), s);
      const hasModel = Boolean(configuredModel);
      const isTrusted = Boolean(s.policy_snapshot && s.policy_snapshot.repo_trusted);
      const hasFiles = Boolean(s.project && s.project.has_local_files);
      host.innerHTML = `<div class="empty-dashboard">
        <div class="row-gap" style="justify-content:center;">
          <span class="tag tag-accent">${esc(s.project.name)}</span>
          <span class="tag">policy: ${esc(s.approval_mode)}</span>
          <span class="tag">${esc((s.pending_cards || []).length)} in inbox</span>
        </div>
        <h1>${esc(s.project.name)}</h1>
        <p class="muted" style="max-width:520px;margin:0;">
          Type a prompt below, browse files and checkpoints in the Context drawer, or open another project.
        </p>
        <div class="onboarding-card">
          <div class="section-head"><span>GET STARTED</span><span class="muted mono">3 steps</span></div>
          <div class="onboarding-steps">
            <div class="onboarding-step${hasModel ? ' is-done' : ''}">
              <strong>1. ${hasModel ? '✓ Model configured' : 'Choose a model'}</strong>
              <span class="muted" style="font-size:12px;">${hasModel ? esc(configuredModel) : 'Pick a provider and a model to talk to'}</span>
              <button type="button" class="btn btn-xs" data-onboard-action="settings">${hasModel ? 'Change model' : 'Choose a model'}</button>
            </div>
            <div class="onboarding-step is-done">
              <strong>2. ✓ Project: ${esc(s.project.name)}</strong>
              <span class="muted" style="font-size:12px;">${isTrusted ? 'Trusted' : 'Not trusted yet: scripts, LSP, MCP and Auto mode stay off'} · policy mode <code>${esc(s.approval_mode)}</code></span>
              <span class="row-gap">
                <button type="button" class="btn btn-xs" data-onboard-action="project">Open another project</button>
                <button type="button" class="btn btn-xs" data-onboard-action="trust">${isTrusted ? 'Untrust' : 'Trust this project'}</button>
              </span>
            </div>
            <div class="onboarding-step">
              <strong>3. Type a prompt</strong>
              <span class="muted" style="font-size:12px;">${hasModel ? 'Ask a question or describe a task. Use <code>@file:</code> or <code>@diff</code> to include files or changes.' : 'Choose a model first, then type a prompt below or pick one of the examples.'}</span>
              <button type="button" class="btn btn-xs btn-primary" data-onboard-action="focus-input">Go to the message box</button>
            </div>
          </div>
        </div>
        <div class="starter-grid">
          <button type="button" class="starter-chip" data-starter="Explore this project structure and summarize the key modules and stack.">
            <strong>Explore the project</strong><br><span class="muted">Map files, entry points, and architecture</span>
          </button>
          <button type="button" class="starter-chip" data-starter="Check git status and summarize any uncommitted changes or recent commits.">
            <strong>Review git status</strong><br><span class="muted">Inspect recent changes safely</span>
          </button>
          <button type="button" class="starter-chip" data-starter="Run diagnostics or tests appropriate for this workspace and report results.">
            <strong>Run checks</strong><br><span class="muted">Verify build, lints, and test suite</span>
          </button>
          <button type="button" class="starter-chip" data-starter="Start a Lite worker to map this repository and summarize the key modules, then report back.">
            <strong>Delegate to workers</strong><br><span class="muted">Start a Lite worker and watch it live</span>
          </button>
          <button type="button" class="starter-chip" data-starter="/briefing">
            <strong>Briefing</strong><br><span class="muted">Inbox items, schedules and crewmates at a glance</span>
          </button>
        </div>
      </div>`;
      return;
    }

    const q = state.chatSearchOpen ? state.chatSearchQuery.trim().toLowerCase() : '';
    const rendered = renderTurnsAndStreamHtml(turns, slot, { mode: 'chat', allowFork: true, searchQuery: q });
    host.innerHTML = rendered.html;
    hydrateImageBlobs(host);
    const countEl = document.getElementById('chat-search-count');
    if (countEl) countEl.textContent = q ? `${rendered.matchCount} match(es)` : '';
    if (scrollBox && wasNearBottom && !state.editingTurn) {
      scrollBox.scrollTop = scrollBox.scrollHeight;
    }
    const jumpBtn = document.getElementById('jump-bottom-btn');
    if (scrollBox && jumpBtn) {
      const dist = scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight;
      jumpBtn.classList.toggle('hidden', dist < 120);
    }
  }

  // A question from the model. The user picks a choice or types their own answer. The answer is
  // text for the model to read: it never approves a tool call.
  function renderQuestionCardHtml(ap, {
    projectId = ap.project_id || '',
    originBadge = `<span class="badge mono">${esc(ap.project_name || projectId)}</span>`,
    queueNavHtml = '', nextHintHtml = '',
  } = {}) {
    const q = ap.question;
    const key = questionKey(projectId, ap.call_id);
    const draft = state.questionDrafts[key] || { text: '', picked: [] };
    const disabled = state.answeringQuestions.has(key) ? ' disabled' : '';
    const projAttr = ` data-question-project="${esc(projectId)}"`;
    const options = (q.options || []).map((o, i) => {
      const desc = o.description ? ` <span class="muted">${esc(o.description)}</span>` : '';
      if (q.multi_select) {
        const checked = draft.picked.includes(o.label) ? ' checked' : '';
        return `<label class="question-option"><input type="checkbox" data-question-pick value="${esc(o.label)}"${checked}${disabled} /> <strong>${esc(o.label)}</strong>${desc}</label>`;
      }
      return `<button type="button" class="btn question-option" data-question-option="${esc(o.label)}" data-question-call="${esc(ap.call_id)}"${projAttr}${disabled} title="Answer with this choice">${i + 1}. <strong>${esc(o.label)}</strong>${desc}</button>`;
    }).join('');
    const asker = q.asker ? `<span class="badge mono">${esc(q.asker)}</span>` : '';
    return `<div class="approval-banner question-card" data-question-card="${esc(ap.call_id)}"${projAttr}>
      <div class="panel-header">
        <div><span class="tag tag-accent">QUESTION</span> ${asker} ${originBadge}</div>
        ${queueNavHtml}
      </div>
      ${ap.project_path ? `<div class="mono muted">📁 ${esc(ap.project_path)}</div>` : ''}
      <div class="question-text">${esc(q.question)}</div>
      ${options ? `<div class="question-options">${options}</div>` : ''}
      <div class="row-gap question-answer-row">
        <label class="question-input">${options ? 'Or type your own answer' : 'Your answer'}
          <input type="text" data-question-input="${esc(ap.call_id)}" value="${esc(draft.text)}"${disabled} />
        </label>
        <button type="button" class="btn btn-primary" data-question-send="${esc(ap.call_id)}"${projAttr}${disabled}>Send answer</button>
        <button type="button" class="btn btn-ghost" data-question-skip="${esc(ap.call_id)}"${projAttr}${disabled} title="The model carries on and states its assumption">Skip</button>
      </div>
      ${nextHintHtml}
    </div>`;
  }

  function questionKey(projectId, callId) {
    return JSON.stringify([projectId, callId]);
  }

  function questionCards(projectId, callId) {
    return [...document.querySelectorAll('[data-question-card]')].filter(card =>
      card.dataset.questionProject === projectId && card.dataset.questionCard === callId);
  }

  // Live updates replace the entire queue. Never move a keystroke to another project or choice.
  function restoreQuestionFocus(card, active) {
    const [current] = questionCards(card.dataset.questionProject, card.dataset.questionCard);
    if (!current) return;
    const control = [...current.querySelectorAll('button, input')].find(el =>
      JSON.stringify(el.dataset) === JSON.stringify(active.dataset) &&
      (!el.hasAttribute('data-question-pick') || el.value === active.value));
    if (!control) return;
    control.focus();
    if (control.hasAttribute('data-question-input')) {
      control.setSelectionRange(active.selectionStart, active.selectionEnd);
    }
  }

  async function answerQuestion(callId, projectId, payload, scope) {
    if (!projectId || !callId) return showToast('Cannot identify this question. Refresh and try again.', true);
    const key = questionKey(projectId, callId);
    if (state.answeringQuestions.has(key)) return;
    state.answeringQuestions.add(key);
    const active = document.activeElement;
    const setDisabled = disabled => {
      for (const card of questionCards(projectId, callId)) {
        for (const el of card.querySelectorAll('button, input')) el.disabled = disabled;
      }
    };
    setDisabled(true);
    try {
      const url = withProject(`/api/questions/${encodeURIComponent(callId)}/answer`, projectId);
      await apiFetch(url, { method: 'POST', body: JSON.stringify(payload) }, false);
      delete state.questionDrafts[key];
      if (projectId === state.activeProjectId && state.focusedApprovalCallId === callId) state.focusedApprovalCallId = null;
      refreshBoard();
      refreshAttention();
    } catch (err) {
      setDisabled(false);
      if (scope.contains(active) && document.activeElement === document.body) restoreQuestionFocus(scope, active);
      showToast(err.message, true);
    } finally {
      state.answeringQuestions.delete(key);
    }
  }

  function collectQuestionAnswer(card, callId) {
    const typed = (card.querySelector('[data-question-input]')?.value || '').trim();
    if (typed) return typed;
    const picked = Array.from(card.querySelectorAll('[data-question-pick]:checked')).map((c) => c.value);
    return picked.join(', ');
  }

  document.addEventListener('input', (e) => {
    const card = e.target.closest && e.target.closest('[data-question-card]');
    if (!card) return;
    state.questionDrafts[questionKey(card.dataset.questionProject, card.dataset.questionCard)] = {
      text: card.querySelector('[data-question-input]')?.value || '',
      picked: Array.from(card.querySelectorAll('[data-question-pick]:checked')).map((c) => c.value),
    };
  });

  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Enter' || e.isComposing || !e.target.matches || !e.target.matches('[data-question-input]')) return;
    e.preventDefault();
    const card = e.target.closest('[data-question-card]');
    const send = card && card.querySelector('[data-question-send]');
    if (send) send.click();
  });

  document.addEventListener('click', (e) => {
    const optBtn = e.target.closest('[data-question-option]');
    if (optBtn) {
      const card = optBtn.closest('[data-question-card]');
      answerQuestion(optBtn.dataset.questionCall, optBtn.dataset.questionProject || '', { answer: optBtn.dataset.questionOption }, card);
      return;
    }
    const sendBtn = e.target.closest('[data-question-send]');
    if (sendBtn) {
      const card = sendBtn.closest('[data-question-card]');
      const answer = collectQuestionAnswer(card, sendBtn.dataset.questionSend);
      if (!answer) {
        showToast('Pick a choice or type an answer first, or press Skip.', true);
        return;
      }
      answerQuestion(sendBtn.dataset.questionSend, sendBtn.dataset.questionProject || '', { answer }, card);
      return;
    }
    const skipBtn = e.target.closest('[data-question-skip]');
    if (skipBtn) {
      const card = skipBtn.closest('[data-question-card]');
      answerQuestion(skipBtn.dataset.questionSkip, skipBtn.dataset.questionProject || '', { declined: true }, card);
    }
  });

  function renderApprovalBanner() {
    const host = document.getElementById('approval-banner-host');
    if (!host) return;
    // A question's text box keeps the cursor when the banner is drawn again.
    const active = document.activeElement;
    const hadFocus = host.contains(active);
    const call = active?.dataset?.approveCall;
    host.innerHTML = renderApprovalListHtml(activeApprovals(), '');
    const input = host.querySelector('[data-question-input]');
    if (!hadFocus) return;
    if (input && input.dataset.questionInput === active.dataset.questionInput) {
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
    } else {
      const same = call && [...host.querySelectorAll('[data-approve-call]')].find(el =>
        el.dataset.approveCall === call && el.dataset.decision === active.dataset.decision &&
        el.dataset.denyReason === active.dataset.denyReason);
      // Never transfer an approval keystroke to a different request.
      (same || document.getElementById('chat-input'))?.focus({ preventScroll: true });
    }
  }

  // The model's checklist for the chat on screen: the whole list from the latest update event.
  function activeChecklist() {
    const sid = activeSessionId();
    if (!sid) return [];
    const key = sessionKey(state.activeProjectId, sid);
    if (state.liveChecklists[key]) return state.liveChecklists[key];
    const events = state.eventsBySession[key] || [];
    for (let i = events.length - 1; i >= 0; i -= 1) {
      const k = events[i].kind || {};
      if (k.type === 'checklist_updated') return k.items || [];
    }
    return [];
  }

  function renderChecklistHtml(items, open) {
    if (!items.length) return '';
    const done = items.filter((i) => i.status === 'done').length;
    const current = items.find((i) => i.status === 'in_progress') || items.find((i) => i.status === 'pending');
    const rows = open
      ? `<ul class="checklist-items">${items.map((i) => {
        const mark = i.status === 'done' ? '✓' : (i.status === 'in_progress' ? '▶' : '○');
        return `<li class="checklist-item is-${esc(i.status)}"><span class="checklist-mark">${mark}</span> ${esc(i.text)}</li>`;
      }).join('')}</ul>`
      : '';
    return `<div class="checklist-strip">
      <button type="button" class="checklist-head" data-checklist-toggle aria-expanded="${open ? 'true' : 'false'}" title="Show or hide the whole checklist">
        <span class="tag tag-accent">Checklist ${done}/${items.length}</span>
        <span class="checklist-current">${esc(current ? current.text : 'all done')}</span>
        <span class="muted">${open ? '▴' : '▾'}</span>
      </button>
      ${rows}
    </div>`;
  }

  function renderChecklistStrip() {
    const host = document.getElementById('checklist-strip-host');
    if (!host) return;
    host.innerHTML = renderChecklistHtml(activeChecklist(), state.checklistOpen);
  }

  document.addEventListener('click', (e) => {
    if (!e.target.closest('[data-checklist-toggle]')) return;
    state.checklistOpen = !state.checklistOpen;
    renderChecklistStrip();
  });

  // Messages typed while a turn runs. The kernel holds them and the turn reads them between tool
  // calls (a `model_input` event of source `queued_user_message` says when). A message the kernel
  // could not take stays here with no id, and is sent as the next prompt when the turn ends.
  function queuedMessages(projectId, sessionId) {
    return state.queuedBySession[sessionKey(projectId, sessionId)] || [];
  }

  function renderQueuedStrip() {
    const host = document.getElementById('queued-strip-host');
    if (!host) return;
    const sid = activeSessionId();
    const list = sid ? queuedMessages(state.activeProjectId, sid) : [];
    if (list.length === 0) {
      host.innerHTML = '';
      return;
    }
    host.innerHTML = `<div class="queued-strip" role="status" aria-label="Queued messages">
      <div class="muted">${list.length === 1 ? '1 message queued' : `${list.length} messages queued`} · the model reads ${list.length === 1 ? 'it' : 'them'} after its current tool call</div>
      ${list.map((m) => `<div class="queued-item">
        <span class="queued-text" title="${esc(m.text)}">${esc(m.text)}</span>
        <button type="button" class="btn btn-xs" data-queue-edit="${esc(m.local)}" title="Take it back into the composer to change it">Edit</button>
        <button type="button" class="btn btn-xs btn-danger" data-queue-remove="${esc(m.local)}" title="Take it back without sending it">Remove</button>
      </div>`).join('')}
    </div>`;
  }

  // Notes typed with a leading `#`: kept above the composer per chat, never sent. They survive a
  // reload (localStorage) because they are the user's own scratch text.
  const NOTE_DRAFTS_KEY = 'epicradle.noteDrafts';
  const NOTE_DRAFTS_MAX = 50;
  function noteDraftsFor(key) {
    if (!key) return [];
    if (!state.noteDraftsLoaded) {
      state.noteDraftsLoaded = true;
      try {
        const stored = JSON.parse(localStorage.getItem(NOTE_DRAFTS_KEY) || '{}');
        // Only well-formed lists of strings are kept; anything else in storage is ignored.
        for (const [k, v] of Object.entries(stored && typeof stored === 'object' ? stored : {})) {
          if (Array.isArray(v) && v.every((x) => typeof x === 'string')) state.noteDrafts[k] = v.slice(0, NOTE_DRAFTS_MAX);
        }
      } catch (_) { /* no storage: in memory only */ }
    }
    return (state.noteDrafts[key] ||= []);
  }
  function saveNoteDrafts() {
    try { localStorage.setItem(NOTE_DRAFTS_KEY, JSON.stringify(state.noteDrafts)); } catch (_) { /* in memory only */ }
  }
  // True when `text` was a draft note (it is kept, not sent).
  function keepAsNoteDraft(text) {
    const t = text.trim();
    // `#` or `# text` is a draft. `#123`, `## Heading` and `#!/bin/sh` are ordinary messages.
    if (!/^#(\s|$)/.test(t)) return false;
    const note = t.slice(1).trim();
    const key = activeComposerContext().contextKey;
    if (!note || !key) { showToast('Type your note after the #. Enter keeps it as a draft that is never sent.'); return 'empty'; }
    const drafts = noteDraftsFor(key);
    if (drafts.length >= NOTE_DRAFTS_MAX) { showToast(`You already have ${NOTE_DRAFTS_MAX} drafts. Remove one first.`); return 'empty'; }
    drafts.push(note);
    saveNoteDrafts();
    renderDraftsStrip();
    showToast(`Draft kept, never sent. \\# starts a real message with #.`);
    return true;
  }

  function renderDraftsStrip() {
    const host = document.getElementById('drafts-strip-host');
    if (!host) return;
    const list = noteDraftsFor(activeComposerContext().contextKey);
    if (list.length === 0) {
      host.innerHTML = '';
      return;
    }
    host.innerHTML = `<div class="queued-strip drafts-strip" aria-label="Drafts">
      <div class="muted">${list.length === 1 ? '1 draft' : `${list.length} drafts`} · never sent</div>
      ${list.map((text, i) => `<div class="queued-item">
        <span class="queued-text" title="${esc(text)}">${esc(text)}</span>
        <button type="button" class="btn btn-xs" data-draft-edit="${i}" aria-label="Edit draft ${i + 1}" title="Take it back into the composer, still led by #">Edit</button>
        <button type="button" class="btn btn-xs btn-danger" data-draft-remove="${i}" aria-label="Remove draft ${i + 1}" title="Delete this draft">Remove</button>
      </div>`).join('')}
    </div>`;
  }

  function takeNoteDraft(index) {
    const list = noteDraftsFor(activeComposerContext().contextKey);
    if (!(index >= 0 && index < list.length)) return null;
    const [text] = list.splice(index, 1);
    saveNoteDrafts();
    renderDraftsStrip();
    return text;
  }

  function editNoteDraft(index) {
    const text = takeNoteDraft(index);
    if (text === null) return;
    const input = document.getElementById('chat-input');
    const existing = input ? input.value : '';
    const value = `# ${text}${existing.trim() ? `\n\n${existing}` : ''}`;
    if (input) {
      input.value = value;
      input.dispatchEvent(new Event('input', { bubbles: true }));
      input.focus();
    }
    showToast('Editing a draft. Send keeps it again; delete the # to send it.');
  }

  document.addEventListener('click', (e) => {
    const edit = e.target.closest && e.target.closest('[data-draft-edit]');
    if (edit) return editNoteDraft(Number(edit.dataset.draftEdit));
    const remove = e.target.closest && e.target.closest('[data-draft-remove]');
    if (remove && takeNoteDraft(Number(remove.dataset.draftRemove)) !== null) showToast('Draft removed');
  });

  // What the turn read: the stored text starts with a marker line the model sees too.
  const QUEUED_MESSAGE_PREFIX = '[The user sent this while you were working]';
  function queuedReadText(kind) {
    const blocks = (kind && kind.message && kind.message.content) || [];
    const joined = blocks.filter((b) => b && b.type === 'text').map((b) => b.text || '').join('\n');
    return (joined.startsWith(QUEUED_MESSAGE_PREFIX) ? joined.slice(QUEUED_MESSAGE_PREFIX.length) : joined).trim();
  }

  function queuedReadsHtml(texts) {
    return (texts || []).map((t) => `<div class="msg-user queued-read"><span class="muted">You (read between tool calls)</span><br>${esc(t)}</div>`).join('');
  }

  // The turn read a queued message: it is no longer waiting.
  function noteQueuedRead(projectId, sessionId, text) {
    const list = queuedMessages(projectId, sessionId);
    const at = list.findIndex((m) => m.sent === text);
    if (at >= 0) list.splice(at, 1);
    const slot = ensureStreamSlot(projectId, sessionId);
    (slot.queuedReads ||= []).push(text);
  }

  async function unqueueOnServer(projectId, sessionId, id) {
    try {
      const res = await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sessionId)}/queue/remove`, projectId), {
        method: 'POST', body: JSON.stringify({ id }),
      }, false);
      if (res && res.removed === false) showToast('That message was already read by the model, so it cannot be taken back.');
    } catch (err) { showToast(err.message, true); }
  }

  async function queueWhileRunning(pid, sid, shown, text) {
    const key = sessionKey(pid, sid);
    const list = (state.queuedBySession[key] ||= []);
    const entry = { local: ++state.queueSeq, id: null, text: shown, sent: text.trim() };
    list.push(entry);
    recordPromptHistory(key, shown);
    renderQueuedStrip();
    try {
      const res = await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/queue`, pid), {
        method: 'POST', body: JSON.stringify({ text: entry.sent }),
      }, false);
      if (list.includes(entry)) entry.id = res.id;
      else await unqueueOnServer(pid, sid, res.id); // edited or removed before the kernel answered
    } catch (err) {
      if (err.status === 409) {
        // The turn ended a moment ago. Nothing is running to read it, so send it as a prompt.
        const at = list.indexOf(entry);
        if (at >= 0) list.splice(at, 1);
        ensureStreamSlot(pid, sid).running = false;
        const snapshot = state.snapshotsByProject[pid];
        if (snapshot) snapshot.running_sessions = (snapshot.running_sessions || []).filter((id) => id !== sid);
        renderQueuedStrip();
        syncComposerRunningState();
        if (pid === state.activeProjectId && sid === activeSessionId()) {
          await handleSlashOrPrompt(shown, [], { noQueue: true });
        }
      }
      // Any other refusal leaves it here, to go out as the next prompt.
    }
  }

  // Takes a queued message out of the queue, and back from the kernel when the kernel holds it.
  function takeQueued(local) {
    const sid = activeSessionId();
    if (!sid) return null;
    const list = queuedMessages(state.activeProjectId, sid);
    const at = list.findIndex((m) => String(m.local) === String(local));
    if (at < 0) return null;
    const [entry] = list.splice(at, 1);
    if (entry.id !== null) unqueueOnServer(state.activeProjectId, sid, entry.id);
    renderQueuedStrip();
    return entry;
  }

  function editQueued(local) {
    const entry = takeQueued(local);
    if (!entry) return;
    const input = document.getElementById('chat-input');
    const existing = input ? input.value : '';
    const text = existing.trim() ? `${entry.text}\n\n${existing}` : entry.text;
    if (input) {
      input.value = text;
      input.dispatchEvent(new Event('input', { bubbles: true }));
      input.focus();
    }
    showToast('Editing a queued message. Send it to queue it again.');
  }

  // The turn ended. Messages typed meanwhile go out as the next prompt, one at a time, unless the
  // turn was stopped or failed: then they go back to the composer, so nothing is sent into a failure.
  async function settleQueuedMessages(pid, sid, reason, failed) {
    const key = sessionKey(pid, sid);
    const list = state.queuedBySession[key];
    if (!list || list.length === 0) return;
    delete state.queuedBySession[key];
    const active = pid === state.activeProjectId && sid === activeSessionId();
    const stopped = failed || ['cancelled', 'failed', 'budget_exceeded'].includes(normalizeFinishReason(reason));
    if (stopped || !active) {
      const input = active ? document.getElementById('chat-input') : null;
      const existing = input ? input.value : (state.draftsByContext[key] || '');
      const draft = [...list.map((m) => m.text), ...(existing ? [existing] : [])].join('\n\n');
      state.draftsByContext[key] = draft;
      if (input) input.value = draft;
      renderQueuedStrip();
      showToast('Your queued message is back in the composer.');
      return;
    }
    const [next, ...rest] = list;
    try {
      await handleSlashOrPrompt(next.text, [], { noQueue: true });
    } catch (err) {
      state.draftsByContext[key] = [next.text, ...rest.map((m) => m.text)].join('\n\n');
      renderQueuedStrip();
      showToast(err.message, true);
      return;
    }
    // The rest wait behind the new turn. The kernel forgot what was queued behind the last one.
    for (const m of rest) await queueWhileRunning(pid, sid, m.text, m.sent);
  }

  document.addEventListener('click', (e) => {
    const edit = e.target.closest && e.target.closest('[data-queue-edit]');
    if (edit) return editQueued(edit.dataset.queueEdit);
    const remove = e.target.closest && e.target.closest('[data-queue-remove]');
    if (remove && takeQueued(remove.dataset.queueRemove)) showToast('Queued message removed');
  });

  function renderDrawer() {
    const body = document.getElementById('drawer-body');
    const s = activeSnapshot();
    if (!body || !s || !state.drawerOpen) return;

    if (state.drawerTab === 'overview') {
      if (state.view === 'bot' || state.view === 'board' || state.view === 'canvases') {
        const bCounts = (state.boardData && state.boardData.counts) || {};
        const workingBots = (state.bots || []).filter((b) => b.running).length;
        const totalPendingAp = (state.botApprovals || []).length + (state.projects || []).reduce((acc, p) => acc + (p.pending_approvals || 0), 0);
        const totalCanvases = (state.canvases || []).length;
        const pinnedCanvases = (state.canvases || []).filter((c) => c.pinned).length;
        const activeScheds = (state.botSchedules || []).filter((sc) => sc.enabled).length;
        const activeDetail = state.activeBotSlug ? state.botDetailsBySlug[state.activeBotSlug] : null;
        const openTodos = ((activeDetail && activeDetail.todos) || []).filter((t) => !t.done).length;
        const projChips = (state.projects || []).map((p) => `<div style="display:flex;justify-content:space-between;align-items:center;font-size:12px;">
          <span>📁 ${esc(p.name)}</span>
          <span class="muted mono">${p.running_turns > 0 ? `${p.running_turns} active` : 'idle'}</span>
        </div>`).join('');
        body.innerHTML = `<div class="card">
            <div class="section-head"><span>BOTS</span><span class="tag">${esc(s.approval_mode)}</span></div>
            <div class="mono">Bots: ${(state.bots || []).length} (${workingBots} working)</div>
            <div class="mono">Projects: ${state.projects.length} open</div>
            <div class="mono">Approvals waiting: ${totalPendingAp}</div>
          </div>
          <div class="card">
            <div class="section-head"><span>BOARD</span></div>
            <div class="mono">Ready: ${bCounts.ready || 0} · In Progress: ${bCounts.in_progress || 0}</div>
            <div class="mono">In Review: ${bCounts.in_review || 0} · Done: ${bCounts.done || 0}</div>
            <div class="mono">Blocked: ${bCounts.blocked || 0} · Failed: ${bCounts.failed || 0}</div>
          </div>
          <div class="card">
            <div class="section-head"><span>CANVASES &amp; SCHEDULES</span></div>
            <div class="mono">Canvases: ${totalCanvases} (${pinnedCanvases} pinned)</div>
            <div class="mono">Active schedules: ${activeScheds} / ${(state.botSchedules || []).length}</div>
            ${state.activeBotSlug ? `<div class="mono">@${esc(state.activeBotSlug)} open agenda: ${openTodos}</div>` : ''}
          </div>
          <div class="card">
            <div class="section-head"><span>PROJECTS</span></div>
            ${projChips || '<span class="muted">None open</span>'}
          </div>`;
        return;
      }
      const otherRunning = state.projects.filter((p) => p.running_turns > 0).length;
      const cards = s.pending_cards || [];
      const cardSnippet = cards.length === 0
        ? '<span class="muted">Nothing in the inbox.</span>'
        : cards.slice(0, 4).map((c) => `<div class="card"><span class="tag tag-warn">${esc(c.attention)}</span><strong>${esc(c.title)}</strong></div>`).join('');
      body.innerHTML = `<div class="card">
          <div class="section-head"><span>THIS PROJECT</span><span class="tag">${esc(s.approval_mode)}</span></div>
          <strong>${esc(s.project.name)}</strong>
          <div class="mono muted">${esc(s.project.path)}</div>
          <div class="muted" style="font-size:12px;">Open projects: ${state.projects.length} (${otherRunning} running)</div>
        </div>
        <div class="card">
          <div class="section-head"><span>INSTRUCTIONS LOADED EVERY TURN</span></div>
          <div class="mono">about ${esc(s.context_bundle.census?.always_on_est_tokens ?? '—')} tokens</div>
          <div class="mono">crewmates: ${(s.crewmates || []).length} · missions: ${(s.missions || []).length}</div>
        </div>
        <div class="card">
          <div class="section-head"><span>INBOX</span></div>
          ${cardSnippet}
        </div>`;
    } else if (state.drawerTab === 'files') {
      if (!s.project.has_local_files) {
        body.innerHTML = '<div class="muted">Files are not available when this project is attached remotely.</div>';
        return;
      }
      if (!state.fileListing) {
        body.innerHTML = '<div class="muted">Loading files…</div>';
        loadProjectFiles('.');
        return;
      }
      const fl = state.fileListing;
      const upBtn = fl.parent_dir
        ? `<button type="button" class="btn btn-xs" data-file-dir="${esc(fl.parent_dir)}">↑ ${esc(fl.parent_dir)}</button>`
        : '';
      const rows = (fl.entries || []).map((ent) => {
        if (ent.kind === 'dir') {
          return `<button type="button" class="file-row" data-file-dir="${esc(ent.path)}"><span>📁 ${esc(ent.name)}</span><span class="muted">dir</span></button>`;
        }
        return `<button type="button" class="file-row" data-file-read="${esc(ent.path)}"><span>📄 ${esc(ent.name)}</span><span class="muted">${esc(ent.size_bytes)}B</span></button>`;
      }).join('');
      const preview = state.selectedFileContent
        ? `<div class="card">
            <div class="panel-header">
              <strong class="mono">${esc(state.selectedFileContent.path)}</strong>
              <button type="button" class="btn btn-xs btn-primary" data-insert-file="${esc(state.selectedFileContent.path)}">Mention in chat</button>
            </div>
            <pre class="code-box">${esc(state.selectedFileContent.content)}</pre>
          </div>`
        : '';
      body.innerHTML = `<div class="row-gap">${upBtn}<span class="mono muted">${esc(fl.dir)}</span></div>
        <div style="display:flex;flex-direction:column;gap:4px;">${rows || '<span class="muted">Empty directory</span>'}</div>
        ${preview}`;
    } else if (state.drawerTab === 'timeline') {
      const sid = activeSessionId();
      if (!sid) {
        body.innerHTML = '<div class="muted">Start a chat to see its checkpoints.</div>';
        return;
      }
      const cps = state.checkpointsBySession[sessionKey(state.activeProjectId, sid)];
      const capture = '<button type="button" class="btn btn-primary btn-xs" data-capture>+ Capture</button>';
      if (!cps) {
        body.innerHTML = '<div class="muted">Loading checkpoints…</div>';
        loadSessionCheckpoints(sid);
        return;
      }
      if (cps.length === 0) {
        body.innerHTML = `<div class="card">
          <div class="panel-header"><strong>No checkpoints yet</strong>${capture}</div>
          <div class="muted" style="margin-top:4px;font-size:12px;">epiCradle saves a checkpoint of your files before each prompt that can change them.</div>
          <button type="button" class="btn btn-xs" style="margin-top:8px;" data-cp-refresh="${esc(sid)}">↻ Refresh</button>
        </div>`;
        return;
      }
      const rows = cps.map((cp) => {
        const pKey = `${sessionKey(state.activeProjectId, sid)}:${cp.seq}`;
        const prev = state.timelinePreviewBySeq[pKey];
        const previewHtml = prev
          ? `<div class="checkpoint-preview-box">
              <div class="muted">${esc(prev.summary || (prev.has_changes ? 'Workspace changes since checkpoint' : 'No file diffs since this checkpoint'))}</div>
              ${prev.diff_preview ? `<pre class="code-box" style="margin-top:6px;">${esc(prev.diff_preview)}</pre>` : ''}
            </div>`
          : '';
        const turn = (state.eventsBySession[sessionKey(state.activeProjectId, sid)] || []).find(e => e.kind.type === 'turn_started' && e.kind.turn_id === cp.turn_id);
        const name = cp.label === 'pre-turn' ? (turn?.kind.user_prompt || 'Before prompt') : cp.label === 'pre-rewind-safety' ? 'Before the rewind' : cp.label;
        return `<div class="checkpoint-item">
          <span class="checkpoint-dot"></span>
          <div class="panel-header" style="margin-bottom:4px;">
            <strong title="${esc(cp.checkpoint_id)}">${esc((name || 'Checkpoint').slice(0, 90))}</strong>
            <span class="tag">#${esc(cp.seq)}</span>
          </div>
          <div class="muted" style="font-size:11.5px;margin-bottom:6px;">${esc(cp.timestamp ? new Date(cp.timestamp).toLocaleString() : '')}</div>
          <div class="row-gap">
            <button type="button" class="btn btn-xs" data-cp-preview-seq="${esc(cp.seq)}">Preview Diff</button>
            <button type="button" class="btn btn-xs btn-danger" data-cp-rewind-id="${esc(cp.checkpoint_id)}" data-cp-rewind-seq="${esc(cp.seq)}">↺ Rewind to here</button>
          </div>
          ${previewHtml}
        </div>`;
      }).join('');
      body.innerHTML = `<div class="panel-header" style="margin-bottom:8px;">
          <strong>Checkpoints (${cps.length})</strong>${capture}
          <button type="button" class="btn btn-xs" data-cp-refresh="${esc(sid)}">↻</button>
        </div>
        <div class="checkpoint-timeline">${rows}</div>`;
    } else if (state.drawerTab === 'activity') {
      const evs = state.tickerByProject[state.activeProjectId] || [];
      body.innerHTML = evs.length === 0
        ? '<span class="muted">Recent events in this project will appear here as they happen.</span>'
        : evs.slice(0, 30).map((ev) => `<div class="file-row" style="cursor:default;"><span><span class="tag tag-accent">#${esc(ev.seq)}</span> ${esc(ev.kind && ev.kind.type)}</span></div>`).join('');
    }
  }

  // Secondary detailed views
  function renderInboxView(s) {
    const cards = s.pending_cards || [];
    const list = cards.length === 0
      ? '<div class="card"><strong>Inbox is empty</strong><span class="muted">Nothing in the inbox needs you.</span></div>'
      : cards.map((c) => `<div class="card ${c.attention === 'urgent' ? 'card-urgent' : 'card-action'}">
          <div class="panel-header">
            <div><span class="tag">${esc(c.attention)}</span> <span class="tag">${esc(c.kind)}</span> <strong>${esc(c.title)}</strong></div>
            <span class="mono muted">${esc(c.id)}</span>
          </div>
          <div>${esc(c.summary)}</div>
          <div class="row-gap">${(c.options || []).map((o) => `<button class="btn ${o.style === 'danger' ? 'btn-danger' : 'btn-primary'}" data-action="resolve-card" data-card-id="${esc(c.id)}" data-choice="${esc(o.id)}">${esc(o.label)}</button>`).join('')}</div>
        </div>`).join('');
    const brief = state.briefingMd
      ? `<div class="card"><div class="section-head"><span>Briefing</span><button class="btn btn-xs" data-action="close-briefing">Hide</button></div><pre class="code-box">${esc(state.briefingMd)}</pre></div>`
      : '';
    return `<div class="panel-header"><h1>Inbox (${cards.length})</h1><button class="btn btn-primary" data-action="fetch-briefing">Generate briefing</button></div>${brief}${list}`;
  }

  const slugField = ['slug', 'Slug', 'slug'];
  const titleField = ['title', 'Title'];
  const records = {
    crewmates: { title: 'Add crewmate', fields: [slugField, ['display_name', 'Name'], ['role', 'Role', 'textarea'],
      ['model_override', 'Model override', 'text', true], ['daily_budget_usd', 'Daily USD cap', 'usd', true]] },
    memory: { title: 'Record observation', session: true, fields: [['key', 'Key'], ['content', 'Observation', 'textarea']] },
    missions: { title: 'Create mission', fields: [slugField, titleField, ['goal', 'Goal', 'textarea'],
      ['checklist', 'Markdown checklist (leave empty to let epiCradle plan it)', 'textarea', true], ['budget_usd', 'USD cap', 'usd', true]] },
    schedules: { title: 'Add interval schedule', fields: [slugField, titleField,
      ['interval_secs', 'Interval in seconds', 'integer'], ['prompt_template', 'Prompt', 'textarea'], ['max_budget_usd', 'USD cap per trigger', 'usd', true]] },
    artifacts: { title: 'Publish report', session: true, fields: [slugField, titleField, ['content', 'Markdown', 'textarea']] },
    budget: { title: 'Chat limits', session: true, fields: [['max_usd', 'USD', 'usd', true],
      ['max_turns', 'Turns', 'integer', true], ['max_output_tokens', 'Output tokens', 'integer', true],
      ['max_steps', 'Steps per turn (all chats)', 'integer', true,
        'How many tool steps one turn may take before it must stop and report. Saved for every chat. Leave empty to keep the current value.']] },
  };

  function recordButton(type) {
    return `<button type="button" class="btn btn-xs" data-record="${type}">${records[type].title}</button>`;
  }

  const recordModal = document.getElementById('record-modal');
  const recordForm = document.getElementById('record-form');
  document.getElementById('record-close').onclick = () => recordModal.classList.add('hidden');

  async function editRecord(type, { focus } = {}) {
    const spec = records[type];
    const pid = state.activeProjectId;
    const sid = activeSessionId();
    if (!spec || !pid) return;
    if (spec.session && !sid) return showToast('Start a chat first.');
    const meter = state.sessionMeters[sessionKey(pid, sid)];
    if (type === 'budget' && !meter) return showToast('Refresh usage first, then edit the limits.');
    const values = type === 'budget' ? { ...meter, max_usd: meter.max_budget_usd } : {};
    if (type === 'budget') {
      // The step limit is a per-person setting, not a chat limit: read it from the global settings.
      try {
        const cfg = await apiFetch('/api/settings', {}, false);
        values.max_steps = cfg.max_steps;
      } catch (_) { /* the field stays empty and keeps the current value */ }
      if (pid !== state.activeProjectId) return;
    }
    document.getElementById('record-title').textContent = spec.title;
    recordForm.innerHTML = `<div class="muted">${esc(activeSnapshot().project.name)}
      ${spec.session ? ' / ' + esc(activeSessionObj()?.title || sid) : ''}
      ${type === 'budget' ? ' · Empty fields clear limits.' : ''}</div>
      ${spec.fields.map(([name, label, kind, optional, help]) => {
        const attrs = `name="${name}" ${optional ? '' : 'required'}`;
        const input = kind === 'integer' ? 'type="number" min="1" step="1"'
          : kind === 'usd' ? 'type="number" min="0" step="any"'
          : kind === 'slug' ? 'pattern="[a-z0-9][a-z0-9_\\-]*"' : 'type="text"';
        return `<label class="field">${label}${optional && type !== 'budget' ? ' (optional)' : ''}
          ${kind === 'textarea' ? `<textarea ${attrs} rows="4"></textarea>` : `<input ${attrs} ${input} value="${esc(values[name] ?? '')}">`}
          ${help ? `<span class="muted field-help">${esc(help)}</span>` : ''}</label>`;
      }).join('')}
      <div role="alert" class="error-text"></div>
      <button type="submit" class="btn btn-primary">${type === 'budget' ? 'Save limits' : spec.title}</button>`;
    recordForm.onsubmit = async e => {
      e.preventDefault();
      const submit = recordForm.querySelector('[type=submit]');
      if (submit.disabled || pid !== state.activeProjectId) return;
      const payload = {};
      const error = recordForm.querySelector('[role=alert]');
      for (const [name, label, kind, optional] of spec.fields) {
        const raw = recordForm.elements.namedItem(name).value.trim();
        if (!raw && !optional) { error.textContent = `Enter ${label}.`; return; }
        if (!raw) continue;
        if (kind === 'integer' || kind === 'usd') {
          const value = Number(raw);
          if (!(value > 0 && Number.isFinite(value)) || (kind === 'integer' && !Number.isSafeInteger(value))) {
            error.textContent = `Enter a positive ${label} value.`;
            return;
          }
          payload[name] = value;
        } else payload[name] = raw;
      }
      if (spec.session && type !== 'budget') payload.session_id = sid;
      // The step limit is saved with the person's global settings, not with the chat.
      const stepLimit = type === 'budget' ? payload.max_steps : undefined;
      if (type === 'budget') delete payload.max_steps;
      submit.disabled = true;
      try {
        if (stepLimit !== undefined) {
          await apiFetch('/api/settings', { method: 'POST', body: JSON.stringify({ max_steps: stepLimit }) });
        }
        const endpoint = type === 'budget' ? `sessions/${encodeURIComponent(sid)}/budget` : type;
        await apiFetch(`/api/${endpoint}`, { method: 'POST', body: JSON.stringify(payload) });
        if (submit.isConnected) recordModal.classList.add('hidden');
        await refreshSnapshot(false, pid);
        showToast('Saved · ' + spec.title);
      } catch (err) { error.textContent = err.message; }
      finally { submit.disabled = false; }
    };
    recordModal.classList.remove('hidden');
    // The dialog manager focuses the first field when the dialog opens; ask for ours just after it.
    if (focus) setTimeout(() => recordForm.elements.namedItem(focus)?.focus(), 0);
  }

  function renderCrewView(s) {
    const crew = s.crewmates || [];
    const facts = s.memory_facts || [];
    const crewHtml = crew.length === 0
      ? '<div class="muted">No crewmates yet. A crewmate is a named agent with its own memory.</div>'
      : crew.map((c) => `<div class="card">
          <div class="panel-header"><strong>${esc(c.display_name)} <span class="mono muted">@${esc(c.slug)}</span></strong><span class="tag">${esc(c.status)}</span></div>
          <div class="muted">${esc(c.role)} | model: <code>${esc(c.model)}</code></div>
          <button class="btn btn-xs" data-action="focus-crewmate" data-slug="${esc(c.slug)}" data-session-id="${esc(c.front_desk_session_id)}">Open front desk chat</button>
        </div>`).join('');
    const factRows = facts.map((f) => {
      const next = f.tier === 'observed_hypothesis' ? 'verified_fact' : (f.tier === 'verified_fact' ? 'policy_directive' : '');
      return `<tr><td class="mono">${esc(f.tier)}</td><td>${esc(f.status)}</td><td><strong>${esc(f.key)}</strong>: ${esc(f.content)}</td><td>${next ? `<button class="btn btn-xs" data-action="promote-memory" data-fact-id="${esc(f.id)}" data-tier="${esc(next)}">Promote ↑</button>` : 'Top tier'}</td></tr>`;
    }).join('');
    return `<div class="panel-header"><h1>Crewmates &amp; Provenance Memory</h1><div class="row-gap">${recordButton("crewmates")}${recordButton("memory")}</div></div>
      <div class="card"><h3>Crewmates (${crew.length})</h3>${crewHtml}</div>
      <div class="card"><h3>Memory Facts (${facts.length})</h3>
        <table class="data-table"><thead><tr><th>Tier</th><th>Status</th><th>Fact</th><th>Action</th></tr></thead>
        <tbody>${factRows || '<tr><td colspan="4" class="muted">No memory facts recorded.</td></tr>'}</tbody></table>
      </div>`;
  }

  function renderMissionsView(s) {
    const missions = s.missions || [];
    const schedules = s.schedules || [];
    return `<div class="panel-header"><h1>Missions (${missions.length}) &amp; Schedules (${schedules.length})</h1><div class="row-gap">${recordButton("missions")}${recordButton("schedules")}</div></div>
      <div class="card"><table class="data-table"><thead><tr><th>Mission</th><th>Status</th><th>Goal</th><th>Action</th></tr></thead>
        <tbody>${missions.map((m) => `<tr><td class="mono">${esc(m.slug)}</td><td>${esc(m.status)}</td><td>${esc(m.goal)}<details><summary>Plan and receipts</summary><pre class="code-box">${esc(JSON.stringify({plan:m.dag_json, receipts:m.verification_receipts},null,2))}</pre></details></td><td><button class="btn btn-xs btn-primary" data-action="run-mission" data-slug="${esc(m.slug)}">▶ Run</button></td></tr>`).join('') || '<tr><td colspan="4" class="muted">No missions created.</td></tr>'}</tbody>
      </table></div>
      <div class="card"><table class="data-table"><thead><tr><th>Schedule</th><th>Status</th><th>Trigger</th><th>Action</th></tr></thead>
        <tbody>${schedules.map((sc) => `<tr><td class="mono">${esc(sc.slug)}</td><td>${esc(sc.status)}</td><td class="mono">${esc(JSON.stringify(sc.trigger))}</td><td><button class="btn btn-xs" data-action="tick-schedule" data-slug="${esc(sc.slug)}">⚡ Tick</button>
          ${sc.status !== 'disabled' ? `<button class="btn btn-xs" data-action="schedule-state" data-slug="${esc(sc.slug)}" data-next="${sc.status === 'active' ? 'pause' : 'resume'}">${sc.status === 'active' ? 'Pause' : 'Resume'}</button>` : ''}
          <button class="btn btn-xs" data-action="schedule-runs" data-slug="${esc(sc.slug)}">History</button></td></tr>`).join('') || '<tr><td colspan="4" class="muted">No schedules yet.</td></tr>'}</tbody>
      </table></div>`;
  }

  function renderXRayView(s) {
    const sessions = [...(s.sessions || [])];
    const sid = activeSessionId();
    if (sid && !sessions.some(session => session.id === sid)) sessions.push({id: sid, title: 'Search result'});
    const events = sid ? (state.eventsBySession[sessionKey(state.activeProjectId, sid)] || []) : [];
    const maxSeq = events.length > 0 ? events[events.length - 1].seq : 0;
    const minSeq = events.length > 0 ? events[0].seq : 0;
    state.scrubSeq = Math.max(minSeq, Math.min(maxSeq, state.scrubSeq));
    const curEv = events.find((e) => e.seq === state.scrubSeq) || events[events.length - 1] || null;
    return `<div class="panel-header">
        <h1>History</h1>
        <select id="xray-session-select">${sessions.map((ss) => `<option value="${esc(ss.id)}"${ss.id === sid ? ' selected' : ''}>${esc(ss.title)}</option>`).join('')}</select>
      </div>
      <form id="session-search" class="row-gap">
        <input type="search" name="query" placeholder="Search every chat in this project…" aria-label="Search the project's event history" required>
        <button class="btn" type="submit">Search</button>
      </form>
      <div id="session-hits" aria-live="polite"></div>
      <div class="card">
        <div class="row-gap">
          <input aria-label="Event sequence" id="xray-slider" type="range" min="${esc(minSeq)}" max="${esc(maxSeq)}" value="${esc(state.scrubSeq)}" style="flex:1;" />
          <span class="mono" id="xray-position">event ${esc(state.scrubSeq)} of ${esc(maxSeq)}</span>
          ${sid && state.scrubSeq > 0 ? `<button class="btn btn-primary" data-action="fork-session" data-seq="${esc(state.scrubSeq)}" title="Branch a new chat from this event. Files are not touched.">⑂ Fork from here</button>` : ''}
        </div>
        <pre class="code-box" id="xray-event">${esc(curEv ? JSON.stringify(curEv, null, 2) : 'No events yet. Send a prompt and they will appear here.')}</pre>
      </div>`;
  }

  function renderArtifactsView(s) {
    const arts = s.artifacts || [];
    const deps = s.deployments || [];
    const preview = state.selectedArtifact
      ? `<div class="card"><strong>${esc(state.selectedArtifact.record.slug)} v${esc(state.selectedArtifact.record.version)}</strong>
          ${String(state.selectedArtifact.record.media_type || '').includes('html')
            ? `<iframe class="sandbox-frame" sandbox="" srcdoc="${esc(state.selectedArtifact.content_utf8 || '')}"></iframe>`
            : `<pre class="code-box">${esc(state.selectedArtifact.content_utf8 || '')}</pre>`}
        </div>`
      : '';
    return `<div class="panel-header"><h1>Artifacts (${arts.length}) &amp; Deployments (${deps.length})</h1>${recordButton("artifacts")}<button class="btn" data-action="reap-deployments">♻ Remove expired</button></div>
      ${preview}
      <div class="card"><table class="data-table"><thead><tr><th>Slug</th><th>Kind</th><th>Fingerprint</th><th>Actions</th></tr></thead>
        <tbody>${arts.map((a) => `<tr><td class="mono">${esc(a.slug)} v${esc(a.version)}</td><td>${esc(a.kind)}</td><td class="mono">${esc(String(a.blob_hash).slice(0, 10))}</td><td class="row-gap"><button class="btn btn-xs" data-action="inspect-artifact" data-id="${esc(a.id)}">Inspect</button><button class="btn btn-xs btn-primary" data-action="deploy-artifact" data-id="${esc(a.id)}">Deploy Local</button></td></tr>`).join('') || '<tr><td colspan="4" class="muted">No artifacts published.</td></tr>'}</tbody>
      </table></div>
      <div class="card"><h3>Deployments</h3><table class="data-table">
        <thead><tr><th>Artifact</th><th>Target</th><th>Status</th><th>TTL</th></tr></thead>
        <tbody>${deps.map(d => `<tr><td>${esc(d.artifact_slug)} v${esc(d.artifact_version)}</td><td>${esc(d.target)}</td><td>${esc(d.status)}</td><td>${esc(d.ttl_seconds)}s</td></tr>`).join('') || '<tr><td colspan="4">No deployments yet.</td></tr>'}</tbody>
      </table></div>`;
  }

  function renderPolicyView(s) {
    const snapshot = s.policy_snapshot || {};
    const audits = snapshot.recent_audits || [];
    const grantSid = activeSessionId();
    const grants = grantSid ? state.grantsBySession[sessionKey(state.activeProjectId, grantSid)] : null;
    const grantsHtml = !grantSid
      ? '<div class="muted">Open a chat to see what it is allowed to do without asking.</div>'
      : !grants
        ? '<div class="muted">Loading…</div>'
        : grants.length === 0
          ? '<div class="muted">Nothing yet. When you choose "Allow all calls of a tool in this chat" or "Allow <code>git status …</code> in this chat" on an approval, or allow something ahead of a prompt below, it is listed here. A choice for this chat lasts until the project is closed or epiCradle restarts, and you can take it back here.</div>'
          : `<table class="data-table"><tbody>${grants.map((g) => `<tr><td>${grantHtml(g)}</td><td><button type="button" class="btn btn-xs btn-danger" data-action="revoke-grant" data-grant="${esc(JSON.stringify(g))}">Revoke</button></td></tr>`).join('')}</tbody></table>`;
    const auditRows = audits.slice(-12).reverse().map((a) => {
      const badge = auditBadge(a);
      return `<tr><td class="mono">${esc(a.tool_name)}</td><td class="mono">${esc(a.target)}</td><td><span class="tag ${badge.cls} mono audit-badge" title="${esc(a.effect)}">${esc(badge.label)}</span></td><td>${esc(a.reason)}</td></tr>`;
    }).join('');
    return `<div class="panel-header"><h1>Policy</h1><button class="btn btn-primary" data-action="run-eval">Run eval</button></div>
      ${state.evalReport ? `<div class="card"><pre class="code-box">${esc(JSON.stringify(state.evalReport, null, 2))}</pre></div>` : ''}
      <div class="card" id="workspace-trust-card" aria-busy="${pendingTrust.has(s.project.id)}">
        <div class="panel-header">
          <h3>Workspace trust <span class="tag ${snapshot.repo_trusted ? 'tag-ok' : 'tag-warn'}">${snapshot.repo_trusted ? 'Trusted' : 'Untrusted'}</span></h3>
          <button type="button" class="btn" data-action="workspace-trust" aria-disabled="${pendingTrust.has(s.project.id)}">${snapshot.repo_trusted ? 'Revoke trust' : 'Trust workspace'}</button>
        </div>
        <div class="mono policy-path">${esc(s.project.path)}</div>
        ${snapshot.auto_presets?.length ? `<div>Auto-selected sandbox presets: ${esc(snapshot.auto_presets.join(', '))}</div>` : ''}
        <div class="muted">${esc(snapshot.sandbox_label || 'Sandbox unknown')} · ${snapshot.total_policies ?? 0} rules${snapshot.enterprise_locked ? ' · Enterprise policy locked' : ''}</div>
        ${snapshot.trust_note ? `<p role="status" style="white-space:pre-wrap;overflow-wrap:anywhere">${esc(snapshot.trust_note)}</p>` : ''}
        <div class="muted field-help">Trust enables project scripts, language servers, MCP servers and Auto mode. It can also allow writes to shared toolchain caches. Review project settings before granting it.</div>
      </div>
      ${grantSid ? taintCardHtml(snapshot) : ''}
      <div class="card" id="approval-grants-card"><h3>Allowed without asking</h3>
        ${grantsHtml}
      </div>
      ${grantSid ? `<div class="card" id="allow-card"><h3>Allow ahead of a prompt</h3>${allowFormHtml()}</div>` : ''}
      <div class="card"><h3>Recent policy decisions (${audits.length})</h3>
        <table class="data-table"><thead><tr><th>Tool</th><th>Target</th><th>Verdict</th><th>Reason</th></tr></thead>
        <tbody>${auditRows || '<tr><td colspan="4" class="muted">No audits yet.</td></tr>'}</tbody></table>
        <div class="muted field-help">ASK: waiting for you · STANDING: an earlier approval covered it · APPROVED / DECLINED: you answered.</div>
      </div>`;
  }

  // Project Launcher Modal
  async function openProjectModal() {
    document.getElementById('project-modal-error').classList.add('hidden');
    const openTrustEl = document.getElementById('open-trust-workspace');
    if (openTrustEl) openTrustEl.checked = false;
    const createTrustEl = document.getElementById('create-trust-workspace');
    if (createTrustEl) createTrustEl.checked = false;
    document.getElementById('project-modal').classList.remove('hidden');
    await browseModalPath('');
  }

  async function browseModalPath(path) {
    try {
      const res = await apiFetch('/api/projects/browse', {
        method: 'POST',
        body: JSON.stringify({ path: path || null }),
      }, false);
      state.browseResult = res;
      document.getElementById('browse-current-path').textContent = res.current_path;
      const openInput = document.getElementById('open-project-path');
      if (!openInput.value) openInput.value = res.current_path;
      const createParent = document.getElementById('create-project-parent');
      if (!createParent.value) createParent.value = res.current_path;
      const list = document.getElementById('browse-list');
      list.innerHTML = (res.entries || []).map((e) => `<button type="button" class="browse-item" data-browse-path="${esc(e.path)}">
        <span>📁 ${esc(e.name)}</span>
        <span>${e.is_repo ? '<span class="tag tag-ok">repo</span>' : ''}</span>
      </button>`).join('') || '<div class="muted" style="padding:12px;">No subdirectories found here.</div>';
    } catch (err) {
      showProjectModalError(err.message);
    }
  }

  function showProjectModalError(msg) {
    const el = document.getElementById('project-modal-error');
    el.textContent = msg;
    el.classList.remove('hidden');
  }

  function computeSlashMatches(rawValue, cmds) {
    const v = String(rawValue || '');
    if (!v.startsWith('/') || v.includes('\n') || v.includes(' ')) return [];
    const q = v.toLowerCase();
    const prefix = cmds.filter((c) => c.cmd.toLowerCase().startsWith(q)).sort((a,b) => Number(b.cmd === q) - Number(a.cmd === q));
    const sub = cmds.filter(
      (c) => !c.cmd.toLowerCase().startsWith(q)
        && (c.cmd.toLowerCase().includes(q.slice(1)) || c.desc.toLowerCase().includes(q.slice(1)))
    );
    return prefix.concat(sub);
  }

  function resolveAutoSlashCommand(trimmed, cmds) {
    if (!trimmed.startsWith('/') || trimmed.includes(' ') || trimmed.includes('\n')) return trimmed;
    const lower = trimmed.toLowerCase();
    const exact = cmds.find((c) => c.cmd.toLowerCase() === lower);
    if (exact) return exact.cmd;
    const matches = computeSlashMatches(trimmed, cmds);
    return matches.length === 1 && matches[0].cmd.startsWith(lower) ? matches[0].cmd : trimmed;
  }

  function renderSlashPopup(inputEl) {
    const popup = document.getElementById('slash-popup');
    if (!popup || !inputEl) return;
    const cmds = inputEl.id === 'bot-chat-input' ? BOT_SLASH_CMDS : SLASH_CMDS;
    const matches = computeSlashMatches(inputEl.value, cmds);
    state.slashMatches = matches;
    if (matches.length === 0) {
      state.slashIdx = 0;
      popup.classList.add('hidden');
      popup.innerHTML = '';
      return;
    }
    if (state.slashIdx >= matches.length || state.slashIdx < 0) state.slashIdx = 0;
    popup.innerHTML = matches.map((m, i) => (
      `<button type="button" class="slash-item${i === state.slashIdx ? ' active' : ''}" data-slash="${esc(m.cmd)}">`
      + `<code>${esc(m.cmd)}</code><span class="muted">${esc(m.desc)}</span></button>`
    )).join('') + `<div class="slash-popup-hint">↑↓ navigate • Tab complete • Enter run • Esc dismiss</div>`;
    popup.classList.remove('hidden');
    const activeItem = popup.querySelector('.slash-item.active');
    if (activeItem && activeItem.scrollIntoView) {
      activeItem.scrollIntoView({ block: 'nearest' });
    }
  }

  async function loadSessionCheckpoints(sid) {
    if (!sid) return [];
    const key = sessionKey(state.activeProjectId, sid);
    try {
      const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/checkpoints`, {}, true);
      for (const preview of Object.keys(state.timelinePreviewBySeq)) {
        if (preview.startsWith(key + ':')) delete state.timelinePreviewBySeq[preview];
      }
      const cps = (res && res.checkpoints) || [];
      state.checkpointsBySession[key] = cps;
      renderDrawer();
      return cps;
    } catch (err) {
      showToast(err.message, true);
      state.checkpointsBySession[key] = [];
      renderDrawer();
      return [];
    }
  }

  function openDeclassifyModal() {
    const sid = activeSessionId();
    if (!sid) {
      showToast('Open a chat first.', true);
      return;
    }
    const modal = document.getElementById('declassify-modal');
    const scopeEl = document.getElementById('declassify-scope-select');
    const justEl = document.getElementById('declassify-justification');
    if (scopeEl) scopeEl.value = 'all';
    if (justEl) justEl.value = '';
    if (modal) {
      modal.classList.remove('hidden');
      setTimeout(() => { if (justEl) justEl.focus(); }, 10);
    }
  }

  async function openCompareApproachesModal(epicId) {
    const bd = state.boardData || { tasks: [] };
    const tasks = (bd.tasks || []).filter((t) => t.epic_id === epicId);
    if (tasks.length === 0) {
      showToast(`No tasks found in epic ${epicId}`, true);
      return;
    }
    const modal = document.getElementById('compare-approaches-modal');
    const titleEl = document.getElementById('compare-approaches-title');
    const metaEl = document.getElementById('compare-approaches-meta');
    const gridEl = document.getElementById('compare-approaches-grid');
    if (!modal || !gridEl) return;
    if (titleEl) titleEl.textContent = 'Compare approaches';
    if (metaEl) metaEl.textContent = `${epicId} · ${tasks.length} worktree(s)`;
    gridEl.innerHTML = '<div class="muted" style="padding:12px;">Loading patches from isolated worktrees…</div>';
    modal.classList.remove('hidden');

    const patches = await Promise.all(tasks.map(async (t) => {
      try {
        const res = await apiFetch(`/api/board/tasks/${encodeURIComponent(t.id)}/patch`, {}, false);
        return { task: t, patch: res && res.patch ? String(res.patch) : '' };
      } catch (err) {
        return { task: t, patch: '', error: err && err.message ? err.message : 'Unable to load patch' };
      }
    }));

    gridEl.innerHTML = patches.map(({ task, patch, error }) => {
      const diffBody = patch
        ? esc(patch.slice(0, 12000))
        : (error ? esc(`Error: ${error}`) : 'No uncommitted patch captured yet.');
      const doneDisabled = task.column === 'done' ? ' disabled' : '';
      return `<div class="compare-col">
        <div class="compare-col-head">
          <strong>${esc(task.title)}</strong>
          <span class="tag">${esc(task.column)}</span>
        </div>
        <div class="mono muted" style="font-size:11.5px;">@${esc(task.owner_bot || 'coder')}${task.worktree_path ? ` · ${esc(task.worktree_path)}` : ''}</div>
        ${task.result_summary ? `<div style="font-size:12px;">${esc(task.result_summary)}</div>` : ''}
        <pre class="compare-diff-box">${diffBody}</pre>
        <div class="row-gap" style="justify-content:flex-end;margin-top:auto;">
          <button type="button" class="btn btn-xs btn-primary" data-pick-winner-task="${esc(task.id)}" data-pick-winner-epic="${esc(epicId)}"${doneDisabled}>
            ${task.column === 'done' ? '✓ Landed' : '★ Pick Winner & Land'}
          </button>
        </div>
      </div>`;
    }).join('');
  }

  function findMentionToken(inputEl) {
    if (!inputEl) return null;
    const pos = typeof inputEl.selectionStart === 'number' ? inputEl.selectionStart : inputEl.value.length;
    const before = inputEl.value.slice(0, pos);
    const m = before.match(/(?:^|\s)(@([^\s]*))$/);
    if (!m) return null;
    const full = m[1];
    const query = m[2] || '';
    const start = pos - full.length;
    return { start, end: pos, full, query };
  }

  function hideMentionPopup() {
    const popup = document.getElementById('mention-popup');
    if (popup) {
      popup.classList.add('hidden');
      popup.innerHTML = '';
    }
    state.mentionMatches = [];
    state.mentionRange = null;
  }

  async function ensureWorkspaceRootFilesLoaded() {
    const s = activeSnapshot();
    const pid = state.activeProjectId;
    if (!s || !s.project || !s.project.has_local_files || !pid) return [];
    if (Array.isArray(state.workspaceFilesCache[pid])) {
      return state.workspaceFilesCache[pid];
    }
    try {
      const res = await apiFetch('/api/files?path=.', {}, true);
      const entries = Array.isArray(res && res.entries) ? res.entries : [];
      state.workspaceFilesCache[pid] = entries;
      return entries;
    } catch (_) {
      return [];
    }
  }

  function renderMentionPopup(inputEl) {
    const popup = document.getElementById('mention-popup');
    if (!popup || !inputEl) return;
    const tok = findMentionToken(inputEl);
    if (!tok || inputEl.value.trimStart().startsWith('/')) {
      hideMentionPopup();
      return;
    }
    state.mentionRange = tok;
    const rawQ = tok.query.toLowerCase();
    const fileQ = rawQ.startsWith('file:') ? rawQ.slice(5) : rawQ;
    const items = [];
    if (!rawQ || 'diff'.startsWith(rawQ) || rawQ.includes('diff')) {
      items.push({ token: '@diff', desc: 'Inject current git diff' });
    }
    const entries = state.workspaceFilesCache[state.activeProjectId];
    if (!entries) {
      ensureWorkspaceRootFilesLoaded().then(() => {
        if (document.activeElement === inputEl) renderMentionPopup(inputEl);
      });
    } else {
      for (const ent of entries) {
        if (ent.kind !== 'file') continue;
        const p = String(ent.path || ent.name || '');
        if (!fileQ || p.toLowerCase().includes(fileQ)) {
          items.push({ token: `@file:${p}`, desc: `${ent.size_bytes || 0}B` });
        }
        if (items.length >= 12) break;
      }
    }
    state.mentionMatches = items;
    if (items.length === 0) {
      popup.classList.add('hidden');
      popup.innerHTML = '';
      return;
    }
    if (state.mentionIdx >= items.length || state.mentionIdx < 0) state.mentionIdx = 0;
    popup.innerHTML = items.map((m, i) => (
      `<button type="button" class="mention-item${i === state.mentionIdx ? ' selected' : ''}" data-mention-insert="${esc(m.token)}">`
      + `<code>${esc(m.token)}</code><span class="muted">${esc(m.desc)}</span></button>`
    )).join('');
    popup.classList.remove('hidden');
  }

  function applyMentionSelection(inputEl, token) {
    if (!inputEl || !token) return;
    const tok = state.mentionRange || findMentionToken(inputEl);
    const val = inputEl.value;
    if (tok) {
      const next = `${val.slice(0, tok.start)}${token} ${val.slice(tok.end)}`;
      inputEl.value = next;
      const cursor = tok.start + token.length + 1;
      inputEl.setSelectionRange(cursor, cursor);
    } else {
      inputEl.value = `${val}${val && !val.endsWith(' ') ? ' ' : ''}${token} `;
    }
    hideMentionPopup();
    inputEl.focus();
  }

  async function expandContextMentions(text) {
    const raw = String(text || '');
    const pid = state.activeProjectId;
    if (!activeSnapshot()?.project.has_local_files) return raw;
    const hasDiff = /(?:^|\s)@diff(?=\s|$|[.,;:!?])/.test(raw);
    const fileMatches = [];
    const seen = new Set();
    const fileRe = /(?:^|\s)@file:([^\s]+)/g;
    let m;
    while ((m = fileRe.exec(raw)) !== null && fileMatches.length < 5) {
      const p = m[1].replace(/[.,;:!?]+$/, '');
      if (p && !seen.has(p)) {
        seen.add(p);
        fileMatches.push(p);
      }
    }
    if (!hasDiff && fileMatches.length === 0) return raw;

    const blocks = [];
    if (hasDiff) {
      try {
        const res = await apiFetch(withProject('/api/git/diff', pid), {}, false);
        const diff = res && res.diff ? String(res.diff).slice(0, 16384) : '';
        if (diff.trim()) {
          blocks.push(`\`\`\`diff\n// @diff\n${diff}\n\`\`\``);
        } else {
          blocks.push('Note: `@diff` matched no uncommitted workspace changes.');
        }
      } catch (err) {
        blocks.push(`Note: could not load \`@diff\` (${err.message || 'error'}).`);
      }
    }
    for (const rel of fileMatches) {
      try {
        const res = await apiFetch(withProject(`/api/files/read?path=${encodeURIComponent(rel)}`, pid), {}, false);
        const content = res && typeof res.content === 'string' ? res.content.slice(0, 16384) : '';
        blocks.push(`\`\`\`\n// @file:${rel}\n${content}\n\`\`\``);
      } catch (err) {
        blocks.push(`Note: could not read \`@file:${rel}\` (${err.message || 'error'}).`);
      }
    }
    return blocks.length > 0 ? `${raw}\n\n---\nAttached Workspace Context:\n\n${blocks.join('\n\n')}` : raw;
  }

  function recordPromptHistory(ctxKey, text) {
    if (!ctxKey || !text) return;
    const arr = state.promptHistoryByContext[ctxKey] || [];
    if (arr[arr.length - 1] !== text) arr.push(text);
    if (arr.length > 100) arr.splice(0, arr.length - 100);
    state.promptHistoryByContext[ctxKey] = arr;
    delete state.historyIdxByContext[ctxKey];
    delete state.draftsByContext[ctxKey];
  }

  async function submitEditedTurn(mode, atSeq, newPrompt, restoreCode = false) {
    const trimmed = String(newPrompt || '').trim();
    if (!trimmed) {
      showToast('Edited message cannot be empty', true);
      return;
    }
    state.editingTurn = null;
    if (mode === 'bot' && state.activeBotSlug) {
      const slug = state.activeBotSlug;
      try {
        const res = await apiFetch(`/api/bots/${encodeURIComponent(slug)}/edit`, {
          method: 'POST',
          body: JSON.stringify({
            at_seq: Number(atSeq),
            prompt: trimmed,
            target_project: state.botTargetProjectId || undefined,
          }),
        }, false);
        if (res && res.session_id) {
          const slot = ensureStreamSlot('__bots__', res.session_id);
          slot.running = true;
          slot.stopping = false;
          slot.startedAt = Date.now();
          slot.activeTool = '';
          slot.prompt = trimmed;
          slot.thinking = '';
          slot.text = '';
          slot.tools = []; slot.workers = [];
        }
        await loadBotDetail(slug);
        syncComposerRunningState();
      } catch (err) {
        showToast(err.message, true);
        await loadBotDetail(slug);
      }
      return;
    }

    const sid = activeSessionId();
    const originProjectId = state.activeProjectId;
    if (!sid) return;
    try {
      const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/edit`, {
        method: 'POST',
        body: JSON.stringify({
          at_seq: Number(atSeq),
          prompt: trimmed,
          restore_code: Boolean(restoreCode),
        }),
      });
      const nextSid = (res && res.session && res.session.id) ? res.session.id : sid;
      state.sessionsByProject[originProjectId] = nextSid;
      const slot = ensureStreamSlot(originProjectId, nextSid);
      slot.running = true;
      slot.stopping = false;
      slot.startedAt = Date.now();
      slot.activeTool = '';
      slot.prompt = trimmed;
      slot.thinking = '';
      slot.text = '';
      slot.tools = []; slot.workers = [];
      await refreshSnapshot(false);
      syncComposerRunningState();
      if (
        res &&
        res.rewind &&
        res.rewind.safety_checkpoint_id &&
        Array.isArray(res.rewind.restored_files) &&
        res.rewind.restored_files.length > 0
      ) {
        const safetyId = res.rewind.safety_checkpoint_id;
        showActionToast(
          res.rewind.diff_summary || 'Files rewound.',
          'Undo rewind',
          async () => {
            try {
              const undone = await apiFetch(
                withProject(`/api/sessions/${encodeURIComponent(sid)}/rewind`, originProjectId),
                {
                  method: 'POST',
                  body: JSON.stringify({ checkpoint_id: safetyId }),
                },
                false
              );
              showToast(undone.diff_summary || 'Undid the rewind: files are back as they were');
              await refreshSnapshot(false);
            } catch (e) { showToast(e.message, true); }
          }
        );
      }
    } catch (err) {
      showToast(err.message, true);
      await refreshSnapshot(false);
    }
  }

  async function sessionAction(cmd, label) {
    const pid = state.activeProjectId;
    const sid = activeSessionId();
    if (!sid) return showToast('Open a project and start a chat first.');
    const path = endpoint => withProject(`/api/sessions/${encodeURIComponent(sid)}/${endpoint}`, pid);
    const current = () => state.activeProjectId === pid && activeSessionId() === sid;
    if (cmd === '/checkpoint') {
      const name = label || await openPromptDialog({
        title: 'Save checkpoint', message: `Save a copy of the project files for ${activeSessionObj()?.title || sid}. You can rewind to it later.`,
        defaultValue: 'Manual checkpoint', confirmLabel: 'Save',
      });
      if (!name || !current()) return;
      const checkpoint = await withProgress('Saving checkpoint', () => apiFetch(path('checkpoints'), {
        method: 'POST', body: JSON.stringify({ label: name }),
      }, false));
      if (!current()) return;
      showToast(`Saved checkpoint #${checkpoint.seq}`);
      await loadSessionEvents(sid, pid);
      if (current()) await handleSlashOrPrompt('/checkpoints');
    } else if (cmd === '/meter') {
      const meter = await apiFetch(path('meter'), {}, false);
      state.sessionMeters[sessionKey(pid, sid)] = meter;
      if (current()) openInspector('workspace');
    } else if (cmd === '/telemetry') {
      const spans = await apiFetch(path('telemetry'), {}, false);
      download(new Blob([JSON.stringify(spans, null, 2)], { type: 'application/json' }), `${sid}-telemetry.json`);
    } else if (cmd === '/reflect') {
      const confirmed = await openConfirmDialog({ title: 'Record lessons?', message: 'Read this chat and save the lessons you can reuse to the experience library.', confirmLabel: 'Record lessons' });
      if (!confirmed || !current()) return;
      const lessons = await withProgress('Recording lessons', () => apiFetch(path('reflect'), { method: 'POST', body: '{}' }, false));
      showToast(lessons.length ? `Recorded ${lessons.length} lesson${lessons.length === 1 ? '' : 's'}.` : 'No new lessons found in this chat.');
    }
  }

  async function handleSlashOrPrompt(rawPrompt, images = [], opts = {}) {
    let trimmed = rawPrompt.trim();
    if (!trimmed && (!Array.isArray(images) || images.length === 0)) return;
    if (trimmed.startsWith('/') && !trimmed.includes(' ') && !trimmed.includes('\n')) {
      trimmed = resolveAutoSlashCommand(trimmed, SLASH_CMDS);
    }
    if (trimmed === '/mermaid' || trimmed === '/swarm') return showSwarm(trimmed === '/swarm');
    if (trimmed === '/prompts') return browsePrompts();
    if (trimmed === '/copy') return copyReply();
    if (trimmed === '/resume') return resumeChat();
    if (trimmed === '/copy-tool') {
      const tool = buildChatTurns(chatHistory()).flatMap(t => t.tools || []).filter(t => t.done).at(-1);
      return tool ? copyToClipboard(toolTranscript(tool)) : showToast('No completed tool calls yet.');
    }
    // `/clear` is a hidden alias of `/new`. Clearing only the draft is Ctrl+U.
    if (trimmed === '/clear') trimmed = '/new';
    if (['/meter', '/telemetry', '/reflect', '/checkpoint'].includes(trimmed) || trimmed.startsWith('/checkpoint ')) {
      return sessionAction(trimmed.split(' ')[0], trimmed.slice('/checkpoint'.length).trim());
    }
    if (trimmed === '/new' || trimmed.startsWith('/new ')) {
      const pid = state.activeProjectId;
      const title = trimmed.slice(4).trim() || 'New chat';
      const created = await apiFetch('/api/sessions', { method: 'POST', body: JSON.stringify({ title }) });
      if (pid !== state.activeProjectId) return;
      state.activeBotSlug = null;
      state.view = 'chat';
      state.selectedCrewmateSlug = '';
      state.chatSearchOpen = false;
      state.chatSearchQuery = '';
      state.editingTurn = null;
      state.pendingImages = [];
      state.sessionsByProject[state.activeProjectId] = created.id;
      await refreshSnapshot(false);
      return;
    }
    if (trimmed === '/stop') { await stopActiveGeneration(); return; }
    if (trimmed === '/compact') {
      const sid = activeSessionId();
      if (!sid) { showToast('Start a chat first; there is nothing to compact yet.'); return; }
      const res = await withProgress('Compacting history', () => apiFetch(`/api/sessions/${encodeURIComponent(sid)}/compact`, { method: 'POST', body: '{}' }));
      await loadSessionEvents(sid);
      renderView();
      const tok = (n) => {
        n = Number(n) || 0;
        if (n < 1000) return String(n);
        if (n < 10000) return `${(n / 1000).toFixed(1)}k`;
        if (n < 1000000) return `${Math.round(n / 1000)}k`;
        return `${(n / 1000000).toFixed(1)}M`;
      };
      const size = (n) => {
        const w = Number(res.context_window) || 0;
        return w ? `${tok(n)} tokens (${Math.round((Number(n) / w) * 100)}% of ${tok(w)})` : `${tok(n)} tokens`;
      };
      const after = Number(res.context_after_tokens) || 0;
      if (res.folded === false) {
        showToast(`${String(res.summary || 'Nothing to compact yet: the history is already short.')}${after ? ` Context stays at ${size(after)}.` : ''}`);
      } else if (after) {
        showToast(`Compacted ${res.compacted_events || 0} earlier events. Context ${tok(res.context_before_tokens)} → ${size(after)}.`);
      } else {
        showToast(`Compacted: folded ${res.compacted_events || 0} earlier events into a summary, freeing about ${res.saved_est_tokens || 0} tokens.`);
      }
      return;
    }
    if (trimmed === '/export') { exportActiveConversationMarkdown(); return; }
    if (trimmed === '/theme') {
      cycleTheme();
      showToast(`Theme: ${state.theme}`);
      return;
    }
    if (trimmed === '/focus') {
      applyFocusMode(!state.focusMode);
      showToast(`Focus mode ${state.focusMode ? 'on' : 'off'}`);
      return;
    }
    if (trimmed === '/help') { openHelpModal(); return; }
    if (trimmed === '/project') { openProjectModal(); return; }
    if (trimmed === '/settings') { await openSettingsModal(); return; }
    if (trimmed === '/plan' || trimmed === '/ask' || trimmed === '/auto') {
      const mode = trimmed.slice(1);
      await apiFetch('/api/policy/mode', { method: 'POST', body: JSON.stringify({ mode }) });
      await refreshSnapshot(false);
      showToast(`Policy mode: ${mode}`);
      return;
    }
    if (trimmed === '/trust' || trimmed === '/untrust') {
      await apiFetch('/api/policy/trust', { method: 'POST', body: JSON.stringify({ trusted: trimmed === '/trust' }) });
      await refreshSnapshot(false);
      return;
    }
    if (trimmed === '/rewind' || trimmed.startsWith('/rewind ')) {
      const sid = activeSessionId();
      const originProjectId = state.activeProjectId;
      if (!sid) return;
      const arg = trimmed.slice(7).trim();
      if (!arg) {
        await loadSessionEvents(sid, originProjectId);
        if (originProjectId !== state.activeProjectId || sid !== activeSessionId()) return;
        const events = state.eventsBySession[sessionKey(originProjectId, sid)] || [];
        const saved = new Set(events.filter(e => e.kind.type === 'workspace_checkpoint' && e.kind.label === 'pre-turn').map(e => e.kind.turn_id));
        const prompts = events.filter(e => e.kind.type === 'turn_started' && saved.has(e.kind.turn_id)).reverse();
        if (!prompts.length) return showToast('No prompts in this chat have a checkpoint to rewind to.');
        const picker = promptPicker(prompts, 'Rewind before prompt');
        const confirmed = openConfirmDialog({
          title: 'Rewind before a prompt',
          message: 'Restore the files and branch the chat before the prompt you choose. The original chat stays as it is, and you can undo the rewind.',
          confirmLabel: 'Restore and branch', danger: true,
        });
        document.getElementById('app-dialog-message').append(picker);
        if (!await confirmed || originProjectId !== state.activeProjectId || sid !== activeSessionId()) return;
        const prompt = prompts.find(ev => String(ev.seq) === picker.querySelector('select').value);
        if (!prompt) return showToast('Choose a matching prompt first.');
        const fork = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/rewind-prompt`, {
          method: 'POST', body: JSON.stringify({ at_seq: prompt.seq }),
        });
        state.draftsByContext[sessionKey(originProjectId, fork.id)] = prompt.kind.user_prompt || '';
        if (originProjectId !== state.activeProjectId || sid !== activeSessionId()) return;
        state.sessionsByProject[originProjectId] = fork.id;
        await refreshSnapshot(false);
        showToast('Files restored and chat branched. Edit the prompt to continue.');
        return;
      }
      if (!await openConfirmDialog({ title: 'Rewind files?', message: `Restore the files of ${activeSnapshot().project.name} to how they were at ${arg}? epiCradle saves a checkpoint of the current files first.`, confirmLabel: 'Rewind', danger: true })) return;
      if (originProjectId !== state.activeProjectId || sid !== activeSessionId()) return;
      const body = /^\d+$/.test(arg) ? { at_seq: Number(arg), restore_code: true } : { checkpoint_id: arg };
      const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/rewind`, {
        method: 'POST',
        body: JSON.stringify(body),
      });
      await refreshSnapshot(false);
      if (
        res &&
        res.safety_checkpoint_id &&
        Array.isArray(res.restored_files) &&
        res.restored_files.length > 0
      ) {
        const safetyId = res.safety_checkpoint_id;
        showActionToast(
          res.diff_summary || 'Files rewound.',
          'Undo rewind',
          async () => {
            try {
              const undone = await apiFetch(
                withProject(`/api/sessions/${encodeURIComponent(sid)}/rewind`, originProjectId),
                {
                  method: 'POST',
                  body: JSON.stringify({ checkpoint_id: safetyId }),
                },
                false
              );
              showToast(undone.diff_summary || 'Undid the rewind: files are back as they were');
              await refreshSnapshot(false);
            } catch (e) { showToast(e.message, true); }
          }
        );
      } else {
        showToast(res.diff_summary || (res.rewound_path ? `Rewound ${res.rewound_path}` : 'There is no saved checkpoint to rewind to.'));
      }
      return;
    }
    if (trimmed === '/checkpoints') {
      const sid = activeSessionId();
      if (!sid) {
        showToast('Start a chat first.', true);
        return;
      }
      if (state.focusMode) applyFocusMode(false);
      state.drawerOpen = true;
      state.drawerTab = 'timeline';
      updateChrome();
      await loadSessionCheckpoints(sid);
      return;
    }
    if (trimmed === '/fork-approaches') {
      const sid = activeSessionId();
      if (!sid) return;
      const raw = await openPromptDialog({
        title: 'Fork Competing Approaches',
        message: 'Enter 2-4 semicolon-separated approaches to run in parallel isolated worktrees.',
        defaultValue: '',
        placeholder: 'Refactor using RwLock; Keep Mutex with lock split',
        confirmLabel: 'Launch Worktrees',
      });
      if (!raw || !raw.trim()) return;
      const parts = raw.split(';').map((s) => s.trim()).filter(Boolean).slice(0, 4);
      if (parts.length === 0) return;
      const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/fork-approaches`, {
        method: 'POST',
        body: JSON.stringify({
          approaches: parts.map((p, idx) => ({ label: `Approach ${idx + 1}: ${p.slice(0, 36)}`, prompt: p })),
        }),
      });
      showToast(`Forked ${(res.tasks || []).length} isolated worktree approaches into epic ${res.epic_id}`);
      state.view = 'board';
      await refreshBoard();
      renderView();
      return;
    }
    if (trimmed === '/briefing') {
      const pid = state.activeProjectId;
      const res = await apiFetch('/api/briefing');
      if (pid !== state.activeProjectId) return;
      state.briefingMd = res.markdown;
      return openInspector('inbox');
    }
    if (trimmed === '/eval') {
      const pid = state.activeProjectId;
      const result = await withProgress('Running checks', () => apiFetch('/api/eval'), { done: 'Checks finished. The results are in Policy & eval.' });
      if (pid !== state.activeProjectId) return;
      state.evalReport = result;
      return openInspector('policy');
    }
    if (trimmed === '/drafts' || trimmed === '/drafts clear' || /^\/drafts\s+\d+$/.test(trimmed)) {
      const list = noteDraftsFor(activeComposerContext().contextKey);
      const nth = /^\/drafts\s+(\d+)$/.exec(trimmed);
      if (nth) {
        const n = Number(nth[1]);
        if (n < 1 || n > list.length) return showToast(list.length ? `Pick a draft from 1 to ${list.length}.` : 'No drafts yet.');
        return editNoteDraft(n - 1);
      }
      if (trimmed === '/drafts clear') {
        const count = list.length;
        list.length = 0;
        saveNoteDrafts();
        renderDraftsStrip();
        return showToast(`${count} draft${count === 1 ? '' : 's'} removed`);
      }
      return showToast(list.length ? `${list.length} draft${list.length === 1 ? '' : 's'}, never sent. Edit one from the strip above the composer; /drafts clear drops them.` : 'No drafts yet. Start a message with # and press Enter to keep it without sending.');
    }
    if (trimmed === '/model' || trimmed === '/models') return openModelEditor();
    if (/^\/(effort|set)(\s|$)/.test(trimmed)) {
      const parts = trimmed.split(/\s+/);
      const sidNow = activeSessionId();
      const base = `/api/sessions/${encodeURIComponent(sidNow)}/settings`;
      const key = parts[0] === '/effort' ? 'effort' : parts[1];
      const value = parts[0] === '/effort' ? parts.slice(1).join(' ') : parts.slice(2).join(' ');
      if (!key || (!value && parts[0] === '/effort')) {
        const now = await apiFetch(base);
        showToast(`Model settings: ${now.summary}. Change one with /effort LEVEL or /set KEY VALUE (${now.keys.join(', ')}).`);
        return;
      }
      try {
        const now = await apiFetch(base, { method: 'POST', body: JSON.stringify({ key, value }) });
        showToast(`Model settings: ${now.summary}.`);
      } catch (err) {
        showToast(String(err && err.message ? err.message : err));
      }
      return;
    }
    if (trimmed === '/events') return openActivityDrawer();
    if (trimmed === '/xray') return openInspector('workspace', { showContext: true });
    if (inspectorKeyForCommand(trimmed)) return openInspector(inspectorKeyForCommand(trimmed));
    if (['/attention', '/board', '/canvases'].includes(trimmed)) {
      state.activeBotSlug = null;
      if (trimmed === '/attention') {
        state.view = 'attention';
        refreshAttention();
      } else if (trimmed === '/board') {
        state.activeBotSlug = null;
        state.view = 'board';
        refreshBoard();
      } else if (trimmed === '/canvases') {
        state.activeBotSlug = null;
        state.view = 'canvases';
        refreshCanvases();
      }
      updateChrome();
      renderView();
      return;
    }

    // Without a model nothing can run. Keep what the person typed and point at the model picker.
    if (!configuredSessionModel(activeSessionObj(), activeSnapshot())) {
      const draftKey = activeComposerContext().contextKey;
      if (draftKey) state.draftsByContext[draftKey] = rawPrompt;
      state.pendingImages = Array.isArray(images) ? images.map((img) => ({ ...img })) : [];
      renderView();
      showProblemToast('No model selected');
      return;
    }

    const pid = state.activeProjectId;
    let sid = activeSessionId();
    if (!sid) {
      if (state.selectedCrewmateSlug) {
        const created = await apiFetch('/api/sessions', { method: 'POST', body: JSON.stringify({ title: 'New chat' }) });
        sid = created.id;
      } else {
        const lead = await apiFetch('/api/crewmates/lead', { method: 'POST', body: '{}' });
        sid = lead.front_desk_session_id;
      }
      if (pid !== state.activeProjectId || activeSessionId()) throw new Error('You switched chats before this was sent. Nothing was sent.');
      state.sessionsByProject[pid] = sid;
    }
    const unexpandedPrompt = trimmed
      ? (state.selectedCrewmateSlug && !trimmed.startsWith('@')
        ? `@${state.selectedCrewmateSlug} ${trimmed}`
        : trimmed)
      : '';
    const finalPrompt = unexpandedPrompt ? await expandContextMentions(unexpandedPrompt) : '';

    const ctxKey = sessionKey(pid, sid);
    if (pid !== state.activeProjectId || sid !== activeSessionId()) {
      state.draftsByContext[ctxKey] = trimmed;
      throw new Error('You switched chats before this was sent, so your prompt was kept as a draft.');
    }
    // A turn is running: hold the message for it to read between tool calls, as the terminal
    // does. Images cannot be queued, so keep them and the text for the next send.
    const runningNow = activeStreamInfo();
    if (!opts.noQueue && runningNow && runningNow.mode === 'chat' && runningNow.running) {
      if (Array.isArray(images) && images.length > 0) {
        state.draftsByContext[ctxKey] = trimmed;
        state.pendingImages = images.map((img) => ({ ...img }));
        renderView();
        showToast('A turn is running. Images cannot be queued, so wait for it to finish or stop it first.', true);
        return;
      }
      await queueWhileRunning(pid, sid, trimmed, finalPrompt);
      return;
    }
    recordPromptHistory(ctxKey, trimmed);

    const slot = ensureStreamSlot(state.activeProjectId, sid);
    slot.running = true;
    slot.stopping = false;
    slot.startedAt = Date.now();
    slot.activeTool = '';
    slot.prompt = finalPrompt;
    slot.thinking = '';
    slot.text = '';
    slot.tools = []; slot.workers = [];
    renderView();
    syncComposerRunningState();

    try {
      const payload = { prompt: finalPrompt };
      if (Array.isArray(images) && images.length > 0) {
        payload.images = images;
      }
      await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/prompt`, {
        method: 'POST',
        body: JSON.stringify(payload),
      });
    } catch (err) {
      if (err.status === 409 && !opts.noQueue && !(Array.isArray(images) && images.length > 0)) {
        // A turn is running that this page did not know about. Hold the message behind it.
        slot.stopping = false;
        renderView();
        syncComposerRunningState();
        await queueWhileRunning(pid, sid, trimmed, finalPrompt);
        return;
      }
      slot.running = false;
      slot.stopping = false;
      state.draftsByContext[ctxKey] = trimmed;
      renderView();
      syncComposerRunningState();
      throw err;
    }
  }

  // Event listeners
  async function authenticate(token) {
    const input = document.getElementById('auth-token-input');
    if (!token) return openAuthGate('');
    input.disabled = true;
    try {
      state.token = token;
      if (!await refreshSnapshot()) {
        if (state.token) openAuthGate('Could not load the workspace. Check the server and retry.');
        return;
      }
      sessionStorage.setItem(TOKEN_KEY, token);
      input.value = '';
      closeAuthGate();
      connectWebSocket();
      refreshDiscoveredModels(true);
      refreshBots(true);
      refreshBoard();
      refreshCanvases();
      refreshBotSchedules();
      refreshAttention();
      refreshKnowledge();
      apiFetch('/api/commands', {}, false).then(items => {
        state.catalog = items;
        if (state.cmdPaletteOpen) renderCommandPalette();
      }).catch(err => showToast(err.message, true));
    } catch (err) {
      openAuthGate('Unable to connect. Check your token and server.');
    } finally {
      input.disabled = false;
      if (!document.getElementById('auth-gate').classList.contains('hidden')) input.focus();
    }
  }

  document.getElementById('auth-form').addEventListener('submit', e => {
    e.preventDefault();
    const input = document.getElementById('auth-token-input');
    if (!input.disabled) authenticate(input.value.trim());
  });

  function applySettingsModelMode(singleMode) {
    const chk = document.getElementById('cfg-single-model-mode');
    const singlePane = document.getElementById('cfg-single-model-pane');
    const perClassPane = document.getElementById('cfg-per-class-pane');
    const matchBtn = document.getElementById('cfg-match-orchestrator-btn');
    if (chk) chk.checked = Boolean(singleMode);
    if (singlePane) singlePane.classList.toggle('hidden', !singleMode);
    if (perClassPane) perClassPane.classList.toggle('hidden', Boolean(singleMode));
    if (matchBtn) matchBtn.classList.toggle('hidden', Boolean(singleMode));
  }

  function syncSettingsModelDropdowns(orchVal, workerVal, defaultVal, preserveProv = false) {
    const defSpec = defaultVal || orchVal || '';
    syncProviderModelPair(
      document.getElementById('cfg-prov-default'),
      document.getElementById('cfg-model-default'),
      document.getElementById('cfg-model-default-custom'),
      document.getElementById('cfg-status-default'),
      defSpec,
      { preserveProv }
    );
    const orchProvEl = document.getElementById('cfg-prov-orchestrator');
    syncProviderModelPair(
      orchProvEl,
      document.getElementById('cfg-class-orchestrator'),
      document.getElementById('cfg-class-orchestrator-custom'),
      document.getElementById('cfg-status-orchestrator'),
      orchVal || '',
      { preserveProv }
    );
    const orchProv = (orchProvEl && orchProvEl.value.trim().toLowerCase()) || parseModelSpecClient(orchVal).provider;
    syncProviderModelPair(
      document.getElementById('cfg-prov-coder'),
      document.getElementById('cfg-class-coder'),
      document.getElementById('cfg-class-coder-custom'),
      document.getElementById('cfg-status-coder'),
      workerVal || '',
      {
        preserveProv,
        inheritFromProv: orchProv,
        inheritProviderLabel: inheritProviderLabelText(orchProv),
      }
    );
  }

  function syncComposerProviderAndModel(overrideProv) {
    const provSel = document.getElementById('chat-provider-select');
    const modelSel = document.getElementById('chat-model-select');
    if (!provSel || !modelSel) return;
    const ctx = activeComposerContext();
    const curVal = readProviderModelValue('chat-provider-select', 'chat-model-select', 'chat-model-custom') || ctx.primaryModel;
    const provId = overrideProv !== undefined
      ? overrideProv
      : (state.composerProviderId || provSel.value || parseModelSpecClient(curVal).provider || '');
    syncProviderModelPair(
      provSel,
      modelSel,
      document.getElementById('chat-model-custom'),
      document.getElementById('chat-model-status'),
      curVal,
      { includeCustom: true, overrideProvider: provId }
    );
    const keyBtn = document.getElementById('chat-add-key-btn');
    if (keyBtn) {
      const info = providerInfo(provId);
      const show = Boolean(info && info.requires_api_key && !info.configured);
      keyBtn.classList.toggle('hidden', !show);
      keyBtn.title = `Configure API key for ${provId || 'provider'}`;
    }
  }

  function syncAllVisibleModelSelects() {
    const settingsModal = document.getElementById('settings-modal');
    if (settingsModal && !settingsModal.classList.contains('hidden')) {
      const defVal = readProviderModelValue('cfg-prov-default', 'cfg-model-default', 'cfg-model-default-custom');
      const orchProvEl = document.getElementById('cfg-prov-orchestrator');
      const orchProv = (orchProvEl && orchProvEl.value.trim().toLowerCase()) || '';
      const orch = readProviderModelValue('cfg-prov-orchestrator', 'cfg-class-orchestrator', 'cfg-class-orchestrator-custom');
      const worker = readProviderModelValue('cfg-prov-coder', 'cfg-class-coder', 'cfg-class-coder-custom', orchProv);
      syncSettingsModelDropdowns(orch, worker, defVal, true);
    }
    const botModal = document.getElementById('bot-modal');
    if (botModal && !botModal.classList.contains('hidden')) {
      syncBotModalDropdowns(true);
    }
    syncComposerProviderAndModel();
    const ctx = activeComposerContext();

    if (state.sessionModelEditorOpen) {
      const orchProvEl = document.getElementById('sess-prov-orch');
      const orchSel = document.getElementById('sess-cls-orch');
      if (orchSel && orchProvEl) {
        const curOrch = readProviderModelValue('sess-prov-orch', 'sess-cls-orch', 'sess-cls-orch-custom')
          || ctx.effOrch
          || '';
        syncProviderModelPair(
          orchProvEl,
          orchSel,
          document.getElementById('sess-cls-orch-custom'),
          document.getElementById('sess-status-orch'),
          curOrch,
          { preserveProv: true }
        );
        const orchProv = orchProvEl.value.trim().toLowerCase() || parseModelSpecClient(curOrch).provider;
        syncProviderModelPair(
          document.getElementById('sess-prov-coder'),
          document.getElementById('sess-cls-coder'),
          document.getElementById('sess-cls-coder-custom'),
          document.getElementById('sess-status-coder'),
          readProviderModelValue('sess-prov-coder', 'sess-cls-coder', 'sess-cls-coder-custom', orchProv),
          {
            emptyModelLabel: 'Inherit default model',
            preserveProv: true,
            inheritFromProv: orchProv,
            inheritProviderLabel: inheritProviderLabelText(orchProv),
          }
        );
      }
    }
  }

  function renderProvidersGrid(providers) {
    const grid = document.getElementById('settings-providers-grid');
    if (!grid) return;
    const focusedId = grid.contains(document.activeElement) && document.activeElement.dataset.providerId;
    grid.innerHTML = (providers || []).map((p) => {
      const models = state.modelsByProvider[p.id];
      const failed = Boolean(state.providerErrors[p.id]);
      const listed = !failed && !state.loadingProviders[p.id] && models?.length > 0;
      const led = listed ? 'led-ok' : failed ? 'led-warn' : 'led-idle';
      const isSelected = state.selectedProviderKeyId === p.id;
      let badgeTxt = 'local';
      if (p.configured) {
        if (p.credential_source === 'stored') badgeTxt = 'key: stored';
        else if (p.credential_source === 'env') badgeTxt = 'key: env';
        else if (p.credential_source === 'aws_profile') badgeTxt = 'aws';
        else badgeTxt = p.local ? 'local' : 'configured';
      } else if (p.requires_api_key || p.env_var) {
        badgeTxt = 'needs key';
      }
      const countNote = state.loadingProviders[p.id] ? ' · checking'
        : failed ? ' · discovery failed'
        : listed ? ' · ' + models.length + ' found' : p.local ? ' · none found' : '';
      return `<button type="button" class="provider-chip${listed ? ' active' : ''}${isSelected ? ' selected' : ''}" data-provider-id="${esc(p.id)}">
        <div class="provider-chip-title">
          <span class="provider-chip-name"><span class="led ${led}"></span><span>${esc(p.label)}</span></span>
          <span class="provider-source-badge${listed ? ' configured' : ''}">${esc(badgeTxt + countNote)}</span>
        </div>
        <div class="mono muted" style="font-size:11px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap;">${esc(p.id)} • ${esc(p.detail)}</div>
      </button>`;
    }).join('');
    if (focusedId) {
      const next = [...grid.children].find(el => el.dataset.providerId === focusedId);
      (next || document.getElementById('settings-discover-btn')).focus({ preventScroll: true });
    }
  }

  function renderProviderKeyEditor(providerId, focusInput = false) {
    const box = document.getElementById('provider-key-editor');
    if (!box) return;
    const pid = String(providerId || '').trim().toLowerCase();
    const info = pid ? providerInfo(pid) : null;
    if (!info) {
      box.classList.add('hidden');
      return;
    }
    state.selectedProviderKeyId = info.id;
    box.classList.remove('hidden');
    document.getElementById('provider-key-title').textContent = `${info.label} (${info.id})`;
    const srcEl = document.getElementById('provider-key-source');
    srcEl.textContent = info.credential_source || 'none';

    const controlsEl = document.getElementById('provider-key-controls');
    const hintEl = document.getElementById('provider-key-hint');
    const clearBtn = document.getElementById('provider-key-clear-btn');
    if (info.requires_api_key) {
      controlsEl.classList.remove('hidden');
      const envNote = info.env_var ? `Env var ${info.env_var} takes precedence when exported. ` : '';
      hintEl.textContent = `${envNote}epiCradle tries the OS keyring first. If unavailable or disabled, keys are saved as plaintext in credentials.json with owner-only permissions (0600).`;
      clearBtn.classList.toggle('hidden', info.credential_source !== 'stored');
    } else {
      controlsEl.classList.add('hidden');
      hintEl.textContent = info.env_var
        ? `Set ${info.env_var} in the server environment to authenticate.`
        : info.detail;
    }

    const statusEl = document.getElementById('provider-key-status');
    if (state.loadingProviders[info.id]) {
      statusEl.textContent = `Querying ${info.label} for live models…`;
      statusEl.className = 'picker-status';
    } else if (state.providerErrors[info.id]) {
      statusEl.textContent = `Unable to find models: ${state.providerErrors[info.id]}`;
      statusEl.className = 'picker-status is-error';
    } else if (Array.isArray(state.modelsByProvider[info.id])) {
      const cnt = state.modelsByProvider[info.id].length;
      statusEl.textContent = cnt > 0
        ? `Discovered ${cnt} live model${cnt === 1 ? '' : 's'} from ${info.label}.`
        : `Unable to find models from ${info.label}.`;
      statusEl.className = cnt > 0 ? 'picker-status' : 'picker-status is-error';
    } else {
      statusEl.textContent = '';
      statusEl.className = 'picker-status hidden';
    }
    renderProvidersGrid(state.discoveredProviders);
    if (focusInput && info.requires_api_key) {
      const inp = document.getElementById('provider-key-input');
      if (inp) inp.focus();
    }
  }

  function mergeProviderModels(providerId, models) {
    const pid = String(providerId || '').trim().toLowerCase();
    const others = (state.discoveredModels || []).filter((m) => m.provider !== pid);
    state.discoveredModels = others.concat(models || []);
    updateRoleSuggestions();
  }

  async function discoverModelsForProvider(providerId, quiet = false) {
    const pid = String(providerId || '').trim().toLowerCase();
    if (!pid) return null;
    state.loadingProviders[pid] = true;
    delete state.providerErrors[pid];
    syncAllVisibleModelSelects();
    if (state.selectedProviderKeyId === pid) renderProviderKeyEditor(pid);

    try {
      const res = await apiFetch(`/api/models/discover?provider=${encodeURIComponent(pid)}`, {}, false);
      if (Array.isArray(res.providers)) state.discoveredProviders = res.providers;
      const models = Array.isArray(res.models) ? res.models : [];
      state.modelsByProvider[pid] = models;
      mergeProviderModels(pid, models);
      if (res.error) {
        state.providerErrors[pid] = res.error;
        logConsole('warn', 'models', `${providerDisplayLabel(pid)}: ${res.error}`);
        if (!quiet) showToast(`Unable to find ${providerDisplayLabel(pid)} models: ${res.error}`, true);
      } else {
        delete state.providerErrors[pid];
        if (!quiet) showToast(`Discovered ${models.length} model${models.length === 1 ? '' : 's'} from ${providerDisplayLabel(pid)}`);
      }
      return res;
    } catch (err) {
      state.modelsByProvider[pid] = [];
      mergeProviderModels(pid, []);
      state.providerErrors[pid] = err.message;
      logConsole('error', 'models', `${providerDisplayLabel(pid)}: ${err.message}`);
      if (!quiet) showToast(err.message, true);
      return null;
    } finally {
      delete state.loadingProviders[pid];
      renderProvidersGrid(state.discoveredProviders);
      if (state.selectedProviderKeyId === pid) renderProviderKeyEditor(pid);
      syncAllVisibleModelSelects();
    }
  }

  async function refreshDiscoveredModels(quiet = false) {
    try {
      const res = await apiFetch('/api/models/discover', {}, false);
      state.discoveredProviders = res.providers || [];
      state.discoveredModels = res.models || [];
      replaceModelsByProvider(state.discoveredModels);
      renderProvidersGrid(state.discoveredProviders);
      if (state.selectedProviderKeyId) renderProviderKeyEditor(state.selectedProviderKeyId);
      syncAllVisibleModelSelects();
      if (!quiet) showToast(`Discovered ${state.discoveredModels.length} models`);
    } catch (err) {
      state.discoveredModels = [];
      replaceModelsByProvider([]);
      for (const p of state.discoveredProviders) state.providerErrors[p.id] = err.message;
      renderProvidersGrid(state.discoveredProviders);
      if (state.selectedProviderKeyId) renderProviderKeyEditor(state.selectedProviderKeyId);
      syncAllVisibleModelSelects();
      if (!quiet) showToast(err.message, true);
    }
  }

  function addStudio(name = '', url = '') {
    const row = document.createElement('div');
    row.className = 'row-gap';
    row.innerHTML = `<label class="field">Name<input required maxlength="64" pattern="[a-z0-9_\\-]+" placeholder="office" /></label>
      <label class="field" style="flex:1">Server URL<input type="url" required placeholder="http://192.168.1.20:1234" /></label>
      <button type="button" class="btn btn-xs">Remove</button>`;
    const [nameEl, urlEl] = row.querySelectorAll('input');
    nameEl.value = name;
    urlEl.value = url;
    row.querySelector('button').onclick = () => row.remove();
    document.getElementById('studio-servers').append(row);
    if (!name) nameEl.focus();
  }

  document.getElementById('studio-add').addEventListener('click', () => addStudio());

  async function openSettingsModal(focusProviderId = null) {
    document.getElementById('settings-modal').classList.remove('hidden');
    document.getElementById('settings-modal-error').classList.add('hidden');
    if (typeof focusProviderId === 'string' && focusProviderId.trim()) {
      state.selectedProviderKeyId = focusProviderId.trim().toLowerCase();
    }
    try {
      const data = await apiFetch('/api/settings', {}, false);
      state.settingsData = data;
      state.discoveredProviders = data.providers || [];
      state.discoveredModels = data.models || [];
      replaceModelsByProvider(state.discoveredModels);
      const cfg = data.settings || {};
      const cls = cfg.model_classes || data.active_model_classes || {};
      const prov = cfg.providers || {};
      document.getElementById('settings-config-path').textContent = data.config_path || '~/.epicradle/config.json';
      const orchVal = cls.orchestrator || cfg.model || data.default_model || '';
      const workerVal = cls.coder || '';
      const singleMode = !cls.coder && !cls.lite && !cls.reviewer;
      document.getElementById('cfg-role-models').innerHTML = roleOverrides('cfg', cls);
      document.getElementById('studio-servers').replaceChildren();
      for (const [name, url] of Object.entries(prov.lmstudio_servers || {})) addStudio(name, url);
      renderProvidersGrid(state.discoveredProviders);
      if (state.selectedProviderKeyId) {
        renderProviderKeyEditor(state.selectedProviderKeyId, true);
      } else {
        document.getElementById('provider-key-editor').classList.add('hidden');
      }
      applySettingsModelMode(singleMode);
      syncSettingsModelDropdowns(orchVal, workerVal, orchVal, false);
      discoverMissingProvidersForSpecs([orchVal, workerVal]);
      document.getElementById('cfg-lmstudio-url').value = prov.lmstudio_url || '';
      document.getElementById('cfg-ollama-url').value = prov.ollama_url || '';
      document.getElementById('cfg-bedrock-region').value = prov.bedrock_region || '';
      document.getElementById('cfg-openai-url').value = prov.openai_base_url || '';
      document.getElementById('cfg-anthropic-url').value = prov.anthropic_base_url || '';
      document.getElementById('cfg-budget-usd').value = cfg.budget_usd != null ? String(cfg.budget_usd) : '';
      document.getElementById('settings-save-btn').textContent = data.can_save
        ? 'Save to ~/.epicradle/config.json'
        : 'Apply Live (Remote Daemon)';
    } catch (err) {
      const errEl = document.getElementById('settings-modal-error');
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  }

  document.getElementById('settings-providers-grid').addEventListener('click', (e) => {
    const chip = e.target.closest('[data-provider-id]');
    if (!chip) return;
    const pid = chip.dataset.providerId;
    document.getElementById('provider-key-input').value = '';
    renderProviderKeyEditor(pid, true);
    if (!state.modelsByProvider[pid] && !state.loadingProviders[pid]) {
      discoverModelsForProvider(pid, true);
    }
  });

  document.getElementById('provider-key-close').addEventListener('click', () => {
    state.selectedProviderKeyId = null;
    document.getElementById('provider-key-editor').classList.add('hidden');
    renderProvidersGrid(state.discoveredProviders);
  });

  document.getElementById('provider-key-discover-btn').addEventListener('click', () => {
    if (state.selectedProviderKeyId) {
      discoverModelsForProvider(state.selectedProviderKeyId, false);
    }
  });

  async function submitProviderCredential(clearKey = false) {
    const pid = state.selectedProviderKeyId;
    if (!pid) return;
    const inp = document.getElementById('provider-key-input');
    const apiKey = clearKey ? '' : (inp ? inp.value.trim() : '');
    if (!clearKey && !apiKey) {
      showToast('Paste an API key first (or click Clear Stored Key)', true);
      return;
    }
    state.loadingProviders[pid] = true;
    renderProviderKeyEditor(pid);
    try {
      const res = await withProgress(clearKey ? 'Removing the key' : 'Saving the key and finding models', () => apiFetch('/api/credentials', {
        method: 'POST',
        body: JSON.stringify({ provider: pid, api_key: apiKey }),
      }, false));
      if (inp) inp.value = '';
      if (Array.isArray(res.providers)) state.discoveredProviders = res.providers;
      const models = Array.isArray(res.models) ? res.models : [];
      state.modelsByProvider[pid] = models;
      mergeProviderModels(pid, models);
      if (res.error) {
        state.providerErrors[pid] = res.error;
        logConsole('warn', 'credentials', `${providerDisplayLabel(pid)}: ${res.error}`);
      } else {
        delete state.providerErrors[pid];
      }
      if (res.cleared) {
        showToast(`Cleared stored key for ${providerDisplayLabel(pid)}`);
      } else if (res.error) {
        showToast(`Saved ${providerDisplayLabel(pid)} key, but discovery failed: ${res.error}`, true);
      } else {
        showToast(`Saved ${providerDisplayLabel(pid)} key (${models.length} models discovered)`);
      }
    } catch (err) {
      showToast(err.message, true);
    } finally {
      delete state.loadingProviders[pid];
      renderProvidersGrid(state.discoveredProviders);
      renderProviderKeyEditor(pid);
      syncAllVisibleModelSelects();
    }
  }

  document.getElementById('provider-key-save-btn').addEventListener('click', () => submitProviderCredential(false));
  document.getElementById('provider-key-clear-btn').addEventListener('click', () => submitProviderCredential(true));

  document.getElementById('cfg-single-model-mode').addEventListener('change', (e) => {
    const singleMode = Boolean(e.target.checked);
    if (singleMode) {
      const orch = readProviderModelValue('cfg-prov-orchestrator', 'cfg-class-orchestrator', 'cfg-class-orchestrator-custom');
      const curDef = readProviderModelValue('cfg-prov-default', 'cfg-model-default', 'cfg-model-default-custom');
      const chosen = orch || curDef;
      if (chosen) {
        syncProviderModelPair(
          document.getElementById('cfg-prov-default'),
          document.getElementById('cfg-model-default'),
          document.getElementById('cfg-model-default-custom'),
          document.getElementById('cfg-status-default'),
          chosen,
          { preserveProv: false }
        );
      }
    } else {
      const defVal = readProviderModelValue('cfg-prov-default', 'cfg-model-default', 'cfg-model-default-custom');
      if (defVal) {
        syncSettingsModelDropdowns(defVal, '', defVal, false);
      }
    }
    applySettingsModelMode(singleMode);
  });

  document.getElementById('cfg-match-orchestrator-btn').addEventListener('click', () => {
    const orch = readProviderModelValue('cfg-prov-orchestrator', 'cfg-class-orchestrator', 'cfg-class-orchestrator-custom');
    if (!orch) {
      showToast('Select an Orchestrator provider and model first', true);
      return;
    }
    syncSettingsModelDropdowns(orch, '', orch, false);
    document.getElementById('cfg-role-models').innerHTML = roleOverrides('cfg', {});
    showToast('Matched all roles to Orchestrator');
  });

  function cascadeProviderInheritChange(containerEl, changedProvEl) {
    const changedId = changedProvEl.id;
    const newProvId = changedProvEl.value.trim().toLowerCase();
    containerEl.querySelectorAll(`.provider-select[data-inherit-from="${changedId}"]`).forEach((depProv) => {
      const modelId = depProv.dataset.modelTarget;
      const modelSel = modelId ? document.getElementById(modelId) : null;
      const customId = modelSel && modelSel.dataset && modelSel.dataset.customTarget;
      const customEl = customId ? document.getElementById(customId) : null;
      const statusEl = modelSel && modelSel.closest('.field') && modelSel.closest('.field').querySelector('.picker-status');
      const isInheriting = depProv.value.trim() === '';
      const curDepVal = isInheriting ? '' : readProviderModelValue(depProv.id, modelId, customId, newProvId);
      syncProviderModelPair(depProv, modelSel, customEl, statusEl, curDepVal, {
        preserveProv: !isInheriting,
        overrideProvider: isInheriting ? '' : undefined,
        inheritFromProv: newProvId,
        inheritProviderLabel: inheritProviderLabelText(newProvId),
      });
    });
  }

  document.getElementById('settings-modal').addEventListener('change', (e) => {
    if (e.target.classList && e.target.classList.contains('provider-select')) {
      const modelId = e.target.dataset.modelTarget;
      const modelSel = modelId ? document.getElementById(modelId) : null;
      const customId = modelSel && modelSel.dataset && modelSel.dataset.customTarget;
      const customEl = customId ? document.getElementById(customId) : null;
      const statusEl = modelSel && modelSel.closest('.field') && modelSel.closest('.field').querySelector('.picker-status');
      const inheritFromId = e.target.dataset.inheritFrom;
      const parentProvEl = inheritFromId ? document.getElementById(inheritFromId) : null;
      const parentProvId = parentProvEl ? parentProvEl.value.trim().toLowerCase() : '';
      const provId = e.target.value.trim().toLowerCase();
      const effectiveProv = provId || parentProvId;

      syncProviderModelPair(e.target, modelSel, customEl, statusEl, '', {
        overrideProvider: provId,
        inheritFromProv: parentProvId,
        inheritProviderLabel: inheritFromId ? inheritProviderLabelText(parentProvId) : undefined,
      });
      cascadeProviderInheritChange(document.getElementById('settings-modal'), e.target);
      if (effectiveProv && (!state.modelsByProvider[effectiveProv] || state.providerErrors[effectiveProv])) {
        discoverModelsForProvider(effectiveProv, true);
      }
      return;
    }
    if (e.target.classList && e.target.classList.contains('model-select')) {
      toggleCustomModelInput(e.target);
    }
  });

  document.getElementById('open-settings-btn').addEventListener('click', () => openSettingsModal());
  document.getElementById('header-model').addEventListener('click', () => openSettingsModal());
  document.getElementById('close-settings-modal').addEventListener('click', () => {
    document.getElementById('settings-modal').classList.add('hidden');
  });
  document.getElementById('settings-discover-btn').addEventListener('click', () => refreshDiscoveredModels(false));

  document.getElementById('settings-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const errEl = document.getElementById('settings-modal-error');
    errEl.classList.add('hidden');
    const budgetRaw = document.getElementById('cfg-budget-usd').value.trim();
    const singleMode = Boolean(document.getElementById('cfg-single-model-mode').checked);
    let modelOut = null;
    let classesOut = { orchestrator: null, coder: null, lite: null, reviewer: null };
    if (singleMode) {
      const defVal = readProviderModelValue('cfg-prov-default', 'cfg-model-default', 'cfg-model-default-custom');
      modelOut = defVal || null;
      classesOut = { orchestrator: modelOut, coder: null, lite: null, reviewer: null };
    } else {
      const orchProvEl = document.getElementById('cfg-prov-orchestrator');
      const orchProv = orchProvEl ? orchProvEl.value.trim().toLowerCase() : '';
      const orch = readProviderModelValue('cfg-prov-orchestrator', 'cfg-class-orchestrator', 'cfg-class-orchestrator-custom');
      const worker = readProviderModelValue('cfg-prov-coder', 'cfg-class-coder', 'cfg-class-coder-custom', orchProv);
      const effOrch = orch || worker || '';
      modelOut = effOrch || null;
      classesOut = {
        orchestrator: modelOut,
        coder: worker || null,
        ...readRoleOverrides('cfg'),
      };
    }
    const studios = new Map();
    for (const row of document.getElementById('studio-servers').children) {
      const [name, url] = Array.from(row.querySelectorAll('input'), el => el.value.trim());
      if (studios.has(name)) {
        errEl.textContent = 'Duplicate LM Studio name: ' + name;
        errEl.classList.remove('hidden');
        return;
      }
      studios.set(name, url);
    }
    const saved = state.settingsData?.settings || {};
    const payload = {
      model: modelOut,
      model_classes: { custom: saved.model_classes?.custom, ...classesOut },
      providers: {
        ...saved.providers,
        lmstudio_servers: Object.fromEntries(studios),
        lmstudio_url: document.getElementById('cfg-lmstudio-url').value.trim() || null,
        ollama_url: document.getElementById('cfg-ollama-url').value.trim() || null,
        bedrock_region: document.getElementById('cfg-bedrock-region').value.trim() || null,
        openai_base_url: document.getElementById('cfg-openai-url').value.trim() || null,
        anthropic_base_url: document.getElementById('cfg-anthropic-url').value.trim() || null,
      },
      budget_usd: budgetRaw ? Number(budgetRaw) : null,
    };
    try {
      const updated = await apiFetch('/api/settings', {
        method: 'POST',
        body: JSON.stringify(payload),
      }, false);
      state.settingsData = updated;
      state.discoveredProviders = updated.providers || [];
      state.discoveredModels = updated.models || [];
      replaceModelsByProvider(state.discoveredModels);
      renderProvidersGrid(state.discoveredProviders);
      document.getElementById('settings-modal').classList.add('hidden');
      await refreshSnapshot(false);
      syncAllVisibleModelSelects();
      showToast('Saved global model & provider settings');
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  document.getElementById('new-project-btn').addEventListener('click', openProjectModal);
  document.getElementById('close-project-modal').addEventListener('click', () => {
    document.getElementById('project-modal').classList.add('hidden');
  });

  document.getElementById('project-modal-tabs').addEventListener('click', (e) => {
    const btn = e.target.closest('[data-pmode]');
    if (!btn) return;
    state.projectModalTab = btn.dataset.pmode;
    document.querySelectorAll('#project-modal-tabs .pill').forEach((p) => p.classList.toggle('active', p.dataset.pmode === state.projectModalTab));
    document.getElementById('pmode-open-pane').classList.toggle('hidden', state.projectModalTab !== 'open');
    document.getElementById('pmode-create-pane').classList.toggle('hidden', state.projectModalTab !== 'create');
  });

  document.getElementById('browse-up-btn').addEventListener('click', () => {
    if (state.browseResult && state.browseResult.parent_path) {
      document.getElementById('open-project-path').value = state.browseResult.parent_path;
      browseModalPath(state.browseResult.parent_path);
    }
  });

  document.getElementById('browse-list').addEventListener('click', (e) => {
    const row = e.target.closest('[data-browse-path]');
    if (!row) return;
    document.getElementById('open-project-path').value = row.dataset.browsePath;
    browseModalPath(row.dataset.browsePath);
  });

  document.getElementById('browse-use-current-btn').addEventListener('click', async () => {
    const path = state.browseResult && state.browseResult.current_path;
    if (!path) return;
    const trustEl = document.getElementById('open-trust-workspace');
    const trust_workspace = Boolean(trustEl && trustEl.checked);
    try {
      const opened = await withProgress('Opening the project', async () => {
        const project = await apiFetch('/api/projects/open', { method: 'POST', body: JSON.stringify({ path, trust_workspace }) }, false);
        document.getElementById('project-modal').classList.add('hidden');
        state.botTargetProjectId = project.id;
        await selectProject(project.id);
        await refreshBots(false);
        return project;
      });
      showToast(`Opened ${opened.name}`);
    } catch (err) { showProjectModalError(err.message); }
  });

  document.getElementById('open-project-path').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      document.getElementById('open-project-submit').click();
    }
  });

  document.getElementById('open-project-submit').addEventListener('click', async () => {
    const path = document.getElementById('open-project-path').value.trim();
    if (!path) return;
    const trustEl = document.getElementById('open-trust-workspace');
    const trust_workspace = Boolean(trustEl && trustEl.checked);
    try {
      const opened = await withProgress('Opening the project', async () => {
        const project = await apiFetch('/api/projects/open', { method: 'POST', body: JSON.stringify({ path, trust_workspace }) }, false);
        document.getElementById('project-modal').classList.add('hidden');
        state.botTargetProjectId = project.id;
        await selectProject(project.id);
        await refreshBots(false);
        return project;
      });
      showToast(`Opened ${opened.name}`);
    } catch (err) { showProjectModalError(err.message); }
  });

  document.getElementById('pmode-create-pane').addEventListener('submit', async (e) => {
    e.preventDefault();
    const parent = document.getElementById('create-project-parent').value.trim();
    const name = document.getElementById('create-project-name').value.trim();
    const init_git = document.getElementById('create-init-git').checked;
    const scaffold_harness = document.getElementById('create-scaffold-harness').checked;
    const createTrustEl = document.getElementById('create-trust-workspace');
    const trust_workspace = Boolean(createTrustEl && createTrustEl.checked);
    const fullPath = parent.endsWith('/') ? `${parent}${name}` : `${parent}/${name}`;
    try {
      const opened = await withProgress('Creating the project', () => apiFetch('/api/projects/open', {
        method: 'POST',
        body: JSON.stringify({ path: fullPath, name, create_if_missing: true, init_git, scaffold_harness, trust_workspace }),
      }, false));
      document.getElementById('project-modal').classList.add('hidden');
      setProject(opened.id);
      state.sessionModelEditorOpen = false;
      await refreshSnapshot(false, opened.id);
      if (state.drawerOpen && state.drawerTab === 'files') {
        await loadProjectFiles('.');
      }
      await refreshBots(false);
      const leadBot = (state.bots || []).find((b) => b.slug === 'lead') || (state.bots || [])[0];
      state.botTargetProjectId = opened.id;
      state.botSubTab = 'chat';
      await selectBot(leadBot ? leadBot.slug : 'lead');
      showToast(`Created ${opened.name} — opened @${leadBot ? leadBot.slug : 'lead'}`);
    } catch (err) { showProjectModalError(err.message); }
  });

  document.getElementById('project-list').addEventListener('click', async (e) => {
    const closeBtn = e.target.closest('[data-close-project]');
    if (closeBtn) {
      e.stopPropagation();
      const pid = closeBtn.dataset.closeProject;
      try {
        await apiFetch(`/api/projects/${encodeURIComponent(pid)}`, { method: 'DELETE' }, false);
        if (state.activeProjectId === pid) {
          setProject(null);
        }
        if (state.botTargetProjectId === pid) {
          state.botTargetProjectId = '';
        }
        await refreshSnapshot(false);
        await refreshBots(false);
        if (state.view === 'bot' && state.activeBotSlug) {
          await loadBotDetail(state.activeBotSlug);
        }
        renderView();
      } catch (err) { showToast(err.message); }
      return;
    }

    const newSessBtn = e.target.closest('[data-new-session]');
    if (newSessBtn) {
      e.stopPropagation();
      try { await handleSlashOrPrompt('/new'); } catch (err) { showToast(err.message); }
      return;
    }

    const archToggle = e.target.closest('[data-toggle-archived]');
    if (archToggle) {
      e.stopPropagation();
      state.showArchivedSessions = !state.showArchivedSessions;
      updateChrome();
      return;
    }

    const subToggle = e.target.closest('[data-toggle-subagents]');
    if (subToggle) {
      e.stopPropagation();
      const pid = subToggle.dataset.toggleSubagents;
      state.expandedSubagentsByProject[pid] = !state.expandedSubagentsByProject[pid];
      updateChrome();
      return;
    }

    const actBtn = e.target.closest('[data-sess-action]');
    if (actBtn) {
      e.stopPropagation();
      const action = actBtn.dataset.sessAction;
      const sid = actBtn.dataset.sessId;
      try {
        if (action === 'stop') {
          await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/cancel`, { method: 'POST', body: '{}' });
        } else if (action === 'rename') {
          const next = await openPromptDialog({
            title: 'Rename chat',
            message: 'Enter a new name for this chat.',
            defaultValue: actBtn.dataset.sessTitle || '',
            confirmLabel: 'Rename',
          });
          if (next && next.trim()) {
            await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/rename`, {
              method: 'POST',
              body: JSON.stringify({ title: next.trim() }),
            });
          }
        } else if (action === 'archive' || action === 'revive') {
          await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/archive`, {
            method: 'POST',
            body: JSON.stringify({ archived: action === 'archive' }),
          });
        }
        await refreshSnapshot(false);
      } catch (err) { showToast(err.message); }
      return;
    }

    const row = e.target.closest('[data-select-session]');
    if (row) {
      e.stopPropagation();
      await selectSession(row.dataset.selectSession);
      return;
    }

    const card = e.target.closest('[data-select-project]');
    if (card) selectProject(card.dataset.selectProject);
  });

  const BOT_PRESETS = {
    cto: {
      slug: 'cto',
      display_name: 'CTO Bot',
      role: 'Chief Technology Officer overseeing architecture, code quality, TDD rigor, and cross-repo engineering delivery.',
      instructions: 'Decompose complex engineering goals into dependency DAG tasks (`board_create_tasks`), enforce TDD & verification gates (`review_required=true`), review real diffs (`bot_read_session`) before closing `in_review` items, coordinate peer Bots via `bot_message`, and keep worker sessions clean (`bot_cleanup`).',
    },
    cmo: {
      slug: 'cmo',
      display_name: 'CMO Bot',
      role: 'Chief Marketing Officer coordinating docs, release notes, positioning, and product messaging across repositories.',
      instructions: 'Coordinate with @cto/@lead via `bot_message` & `bot_inbox`, inspect features via parallel `lite` workers, queue documentation/launch deliverables on the Kanban board, and surface concise launch-ready summaries.',
    },
    ops: {
      slug: 'ops',
      display_name: 'Ops / SRE Bot',
      role: 'Reliability and Operations Lead monitoring builds, CI hygiene, deployments, and cross-project runtime health.',
      instructions: 'Run verification passes across repos via parallel worker tasks (`board_create_tasks`), isolate failures rapidly, alert peers via `bot_message`, clean up finished workers, and escalate only real operational risks.',
    },
    security: {
      slug: 'security',
      display_name: 'Security Bot',
      role: 'Application & Policy Security Auditor verifying least-privilege boundaries, secrets hygiene, and taint controls across projects.',
      instructions: 'Launch focused security audit workers across repos, coordinate findings with @cto/@lead via `bot_message`, block unsafe promotions on the Swarm Board, and immediately escalate policy/approval risks.',
    },
    custom: {
      slug: '',
      display_name: '',
      role: '',
      instructions: '',
    },
  };

  function syncBotModalDropdowns(preserveProv = false, explicitBotClasses = null) {
    const mc = explicitBotClasses || {};
    if (!preserveProv) document.getElementById('bot-role-models').innerHTML = roleOverrides('bot', mc);
    const orchProvEl = document.getElementById('bot-prov-orchestrator');
    const s = activeSnapshot();
    const gc = (s && s.model_classes) || {};
    const globalOrch = gc.orchestrator || (s && s.model_name) || '';
    const globalOrchProv = parseModelSpecClient(globalOrch).provider;

    const orchVal = preserveProv
      ? readProviderModelValue('bot-prov-orchestrator', 'bot-model-orchestrator', 'bot-model-orchestrator-custom', globalOrchProv)
      : mc.orchestrator || '';
    syncProviderModelPair(
      orchProvEl,
      document.getElementById('bot-model-orchestrator'),
      document.getElementById('bot-model-orchestrator-custom'),
      document.getElementById('bot-status-orchestrator'),
      orchVal,
      { preserveProv, emptyLabel: inheritProviderLabelText(globalOrchProv, 'Inherit Global Provider') }
    );
    const effectiveOrchProv = (orchProvEl && orchProvEl.value.trim().toLowerCase()) || parseModelSpecClient(orchVal).provider || globalOrchProv;
    syncProviderModelPair(
      document.getElementById('bot-prov-coder'),
      document.getElementById('bot-model-coder'),
      document.getElementById('bot-model-coder-custom'),
      document.getElementById('bot-status-coder'),
      preserveProv
        ? readProviderModelValue('bot-prov-coder', 'bot-model-coder', 'bot-model-coder-custom', effectiveOrchProv)
        : mc.coder || '',
      {
        preserveProv,
        inheritFromProv: effectiveOrchProv,
        inheritProviderLabel: inheritProviderLabelText(effectiveOrchProv, 'Inherit Bot / Global Provider'),
      }
    );
  }

  function renderBotScopeCheckboxes(selectedIds) {
    const scopeAllEl = document.getElementById('bot-scope-all');
    const listEl = document.getElementById('bot-scope-list');
    const allProjects = !selectedIds || selectedIds.length === 0;
    scopeAllEl.checked = allProjects;
    listEl.classList.toggle('hidden', allProjects);
    listEl.innerHTML = (state.projects || []).map((p) => {
      const chk = (!allProjects && selectedIds.includes(p.id)) ? ' checked' : '';
      return `<label class="bot-scope-item"><input type="checkbox" value="${esc(p.id)}"${chk} /><span>📁 ${esc(p.name)}</span></label>`;
    }).join('') || '<span class="muted">No project is open. Click + Project to open a folder.</span>';
  }

  function openBotModal(editSlug = null) {
    state.botModalEditSlug = editSlug || null;
    const modal = document.getElementById('bot-modal');
    const errEl = document.getElementById('bot-modal-error');
    errEl.classList.add('hidden');
    modal.classList.remove('hidden');

    const slugEl = document.getElementById('bot-slug');
    const nameEl = document.getElementById('bot-display-name');
    const roleEl = document.getElementById('bot-role');
    const instrEl = document.getElementById('bot-instructions');
    const delBtn = document.getElementById('bot-delete-btn');
    const presetsWrap = document.getElementById('bot-presets-wrap');

    document.querySelectorAll('#bot-preset-chips .preset-chip').forEach((c) => c.classList.remove('active'));

    if (editSlug) {
      const bot = (state.bots || []).find((b) => b.slug === editSlug) || (state.botDetailsBySlug[editSlug] && state.botDetailsBySlug[editSlug].bot);
      document.getElementById('bot-modal-title').textContent = `Configure @${editSlug}`;
      document.getElementById('bot-modal-mode-badge').textContent = 'edit';
      document.getElementById('bot-save-btn').textContent = 'Save Changes';
      presetsWrap.classList.add('hidden');
      slugEl.value = (bot && bot.slug) || editSlug;
      slugEl.disabled = true;
      nameEl.value = (bot && bot.display_name) || '';
      roleEl.value = (bot && bot.role) || '';
      instrEl.value = (bot && bot.instructions) || '';
      delBtn.classList.toggle('hidden', editSlug === 'lead');
      renderBotScopeCheckboxes((bot && bot.project_ids) || []);
      const mc = (bot && bot.model_classes) || {};
      syncBotModalDropdowns(false, mc);
      discoverMissingProvidersForSpecs([mc.orchestrator || '', mc.coder || '']);
    } else {
      document.getElementById('bot-modal-title').textContent = 'New Cross-Project Bot';
      document.getElementById('bot-modal-mode-badge').textContent = 'create';
      document.getElementById('bot-save-btn').textContent = 'Create Bot';
      presetsWrap.classList.remove('hidden');
      slugEl.value = '';
      slugEl.disabled = false;
      nameEl.value = '';
      roleEl.value = '';
      instrEl.value = '';
      delBtn.classList.add('hidden');
      renderBotScopeCheckboxes([]);
      syncBotModalDropdowns(false, {});
    }
  }

  document.getElementById('new-bot-btn').addEventListener('click', () => openBotModal(null));
  document.getElementById('close-bot-modal').addEventListener('click', () => {
    document.getElementById('bot-modal').classList.add('hidden');
  });
  document.getElementById('bot-scope-all').addEventListener('change', (e) => {
    document.getElementById('bot-scope-list').classList.toggle('hidden', e.target.checked);
  });
  document.getElementById('bot-preset-chips').addEventListener('click', (e) => {
    const chip = e.target.closest('[data-bot-preset]');
    if (!chip) return;
    const preset = BOT_PRESETS[chip.dataset.botPreset];
    if (!preset) return;
    document.querySelectorAll('#bot-preset-chips .preset-chip').forEach((c) => c.classList.toggle('active', c === chip));
    document.getElementById('bot-slug').value = preset.slug;
    document.getElementById('bot-display-name').value = preset.display_name;
    document.getElementById('bot-role').value = preset.role;
    document.getElementById('bot-instructions').value = preset.instructions;
  });
  document.getElementById('bot-modal').addEventListener('change', (e) => {
    if (e.target.classList && e.target.classList.contains('provider-select')) {
      const modelId = e.target.dataset.modelTarget;
      const modelSel = modelId ? document.getElementById(modelId) : null;
      const customId = modelSel && modelSel.dataset && modelSel.dataset.customTarget;
      const customEl = customId ? document.getElementById(customId) : null;
      const statusEl = modelSel && modelSel.closest('.field') && modelSel.closest('.field').querySelector('.picker-status');
      const inheritFromId = e.target.dataset.inheritFrom;
      const parentProvEl = inheritFromId ? document.getElementById(inheritFromId) : null;
      const s = activeSnapshot();
      const gc = (s && s.model_classes) || {};
      const globalOrchProv = parseModelSpecClient(gc.orchestrator || (s && s.model_name) || '').provider;
      const parentProvId = (parentProvEl ? parentProvEl.value.trim().toLowerCase() : '') || (inheritFromId ? globalOrchProv : '');
      const provId = e.target.value.trim().toLowerCase();
      const effectiveProv = provId || parentProvId || globalOrchProv;
      syncProviderModelPair(e.target, modelSel, customEl, statusEl, '', {
        overrideProvider: provId,
        inheritFromProv: parentProvId || globalOrchProv,
        inheritProviderLabel: inheritFromId
          ? inheritProviderLabelText(parentProvId || globalOrchProv, 'Inherit Bot / Global Provider')
          : inheritProviderLabelText(globalOrchProv, 'Inherit Global Provider'),
      });
      cascadeProviderInheritChange(document.getElementById('bot-modal'), e.target);
      if (effectiveProv && (!state.modelsByProvider[effectiveProv] || state.providerErrors[effectiveProv])) {
        discoverModelsForProvider(effectiveProv, true);
      }
      return;
    }
    if (e.target.classList && e.target.classList.contains('model-select')) {
      toggleCustomModelInput(e.target);
    }
  });
  document.getElementById('bot-delete-btn').addEventListener('click', async () => {
    const slug = state.botModalEditSlug;
    if (!slug) return;
    const confirmed = await openConfirmDialog({
      title: `Delete @${slug}?`,
      message: 'Active board tasks owned by this Bot will be reassigned to @lead.',
      confirmLabel: 'Delete Bot',
      danger: true,
    });
    if (!confirmed) return;
    try {
      await apiFetch(`/api/bots/${encodeURIComponent(slug)}/delete`, { method: 'POST', body: '{}' }, false);
      document.getElementById('bot-modal').classList.add('hidden');
      if (state.activeBotSlug === slug) {
        state.activeBotSlug = null;
        state.view = 'chat';
      }
      await refreshBots();
      renderView();
      showToast(`Deleted @${slug}`);
    } catch (err) {
      const errEl = document.getElementById('bot-modal-error');
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });
  document.getElementById('bot-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const errEl = document.getElementById('bot-modal-error');
    errEl.classList.add('hidden');
    const slug = document.getElementById('bot-slug').value.trim().toLowerCase();
    const display_name = document.getElementById('bot-display-name').value.trim();
    const role = document.getElementById('bot-role').value.trim();
    const instructions = document.getElementById('bot-instructions').value.trim() || null;
    const scopeAll = document.getElementById('bot-scope-all').checked;
    const project_ids = scopeAll
      ? []
      : Array.from(document.querySelectorAll('#bot-scope-list input[type="checkbox"]:checked')).map((c) => c.value);
    const s = activeSnapshot();
    const gc = (s && s.model_classes) || {};
    const globalOrchProv = parseModelSpecClient(gc.orchestrator || (s && s.model_name) || '').provider;
    const orchProvEl = document.getElementById('bot-prov-orchestrator');
    const botOrchProv = (orchProvEl && orchProvEl.value.trim().toLowerCase()) || globalOrchProv;
    const orch = readProviderModelValue('bot-prov-orchestrator', 'bot-model-orchestrator', 'bot-model-orchestrator-custom', globalOrchProv);
    const worker = readProviderModelValue('bot-prov-coder', 'bot-model-coder', 'bot-model-coder-custom', botOrchProv);
    const model_classes = {
      orchestrator: orch || null,
      coder: worker || null,
      ...readRoleOverrides('bot'),
      custom: state.bots.find(b => b.slug === state.botModalEditSlug)?.model_classes?.custom,
    };

    try {
      let saved = null;
      if (state.botModalEditSlug) {
        saved = await apiFetch(`/api/bots/${encodeURIComponent(state.botModalEditSlug)}/update`, {
          method: 'POST',
          body: JSON.stringify({ display_name, role, instructions, project_ids, model_classes }),
        }, false);
        showToast(`Updated Bot @${saved.slug}`);
      } else {
        saved = await apiFetch('/api/bots', {
          method: 'POST',
          body: JSON.stringify({ slug, display_name, role, instructions, project_ids, model_classes }),
        }, false);
        showToast(`Created Bot @${saved.slug}`);
      }
      document.getElementById('bot-modal').classList.add('hidden');
      await refreshBots();
      await selectBot(saved.slug);
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });
  document.getElementById('open-attention-quick-btn').addEventListener('click', () => {
    state.activeBotSlug = null;
    state.view = 'attention';
    updateChrome();
    renderView();
    refreshAttention();
  });
  document.getElementById('open-board-quick-btn').addEventListener('click', () => {
    state.activeBotSlug = null;
    state.view = 'board';
    updateChrome();
    renderView();
    refreshBoard();
  });
  document.getElementById('open-canvases-quick-btn').addEventListener('click', () => {
    state.activeBotSlug = null;
    state.view = 'canvases';
    updateChrome();
    renderView();
    refreshCanvases();
  });

  function syncScheduleTriggerFields() {
    const kind = document.getElementById('sched-trigger-type').value;
    document.getElementById('sched-cron-fields').classList.toggle('hidden', kind !== 'cron');
    document.getElementById('sched-interval-fields').classList.toggle('hidden', kind !== 'interval');
    document.getElementById('sched-event-fields').classList.toggle('hidden', kind !== 'swarm_event');
    document.getElementById('sched-webhook-fields').classList.toggle('hidden', kind !== 'webhook');
  }

  function slugifyTitle(text) {
    return String(text || '')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 48);
  }

  function openScheduleModal(botSlug) {
    const slug = botSlug || state.activeBotSlug || 'lead';
    document.getElementById('sched-bot-badge').textContent = '@' + slug;
    document.getElementById('schedule-modal').dataset.botSlug = slug;
    document.getElementById('schedule-modal-error').classList.add('hidden');
    document.getElementById('sched-title').value = '';
    const schedSlugEl = document.getElementById('sched-slug');
    schedSlugEl.value = '';
    schedSlugEl.dataset.userEdited = '0';
    document.getElementById('sched-trigger-type').value = 'cron';
    document.getElementById('sched-cron-expr').value = '0 9 * * 1-5';
    document.getElementById('sched-timezone').value = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
    document.getElementById('sched-interval-secs').value = '300';
    document.getElementById('sched-webhook-source').value = 'github';
    document.getElementById('sched-webhook-secret').value = '';
    document.getElementById('sched-predicate').value = '';
    document.getElementById('sched-prompt').value = '';
    document.getElementById('sched-attention').value = 'digest';
    const projSel = document.getElementById('sched-project-hint');
    projSel.innerHTML = '<option value="">Default / First open project</option>' +
      (state.projects || []).map((p) => `<option value="${esc(p.id)}">${esc(p.name)}</option>`).join('');
    syncScheduleTriggerFields();
    document.getElementById('schedule-modal').classList.remove('hidden');
  }

  document.getElementById('close-schedule-modal').addEventListener('click', () => {
    document.getElementById('schedule-modal').classList.add('hidden');
  });
  document.getElementById('sched-slug').addEventListener('input', (e) => {
    e.target.dataset.userEdited = e.target.value.trim() ? '1' : '0';
  });
  document.getElementById('sched-title').addEventListener('input', (e) => {
    const slugEl = document.getElementById('sched-slug');
    if (slugEl.dataset.userEdited !== '1') {
      slugEl.value = slugifyTitle(e.target.value);
    }
  });
  document.getElementById('sched-trigger-type').addEventListener('change', syncScheduleTriggerFields);
  document.getElementById('sched-preset-chips').addEventListener('click', (e) => {
    const chip = e.target.closest('[data-sched-preset]');
    if (!chip) return;
    const p = chip.dataset.schedPreset;
    if (p === 'daily_git') {
      document.getElementById('sched-title').value = 'Morning Repo Health Check';
      document.getElementById('sched-slug').value = 'morning-git-health';
      document.getElementById('sched-trigger-type').value = 'cron';
      document.getElementById('sched-cron-expr').value = '0 9 * * 1-5';
      document.getElementById('sched-predicate').value = 'git status --porcelain && git rev-parse --short HEAD';
      document.getElementById('sched-prompt').value = 'Inspect repository changes ({{delta}}) and refresh the engineering Living Canvas.';
      document.getElementById('sched-attention').value = 'digest';
    } else if (p === 'epic_review') {
      document.getElementById('sched-title').value = 'Epic Completion Audit';
      document.getElementById('sched-slug').value = 'epic-audit';
      document.getElementById('sched-trigger-type').value = 'swarm_event';
      document.getElementById('sched-event-name').value = 'epic_completed';
      document.getElementById('sched-predicate').value = '';
      document.getElementById('sched-prompt').value = 'Epic event triggered ({{payload}}). Verify outputs, update Living Canvas metrics, and summarize results.';
      document.getElementById('sched-attention').value = 'notify';
    } else if (p === 'fail_triage') {
      document.getElementById('sched-title').value = 'Failed Task Auto-Triage';
      document.getElementById('sched-slug').value = 'fail-triage';
      document.getElementById('sched-trigger-type').value = 'swarm_event';
      document.getElementById('sched-event-name').value = 'task_failed';
      document.getElementById('sched-predicate').value = '';
      document.getElementById('sched-prompt').value = 'Investigate failed task ({{payload}}) and post remediation notes or a retry plan.';
      document.getElementById('sched-attention').value = 'notify';
    } else if (p === 'ci_webhook') {
      document.getElementById('sched-title').value = 'CI Webhook Listener';
      document.getElementById('sched-slug').value = 'ci-webhook';
      document.getElementById('sched-trigger-type').value = 'webhook';
      document.getElementById('sched-webhook-source').value = 'github';
      document.getElementById('sched-predicate').value = '';
      document.getElementById('sched-prompt').value = 'Process CI webhook payload ({{payload}}) and update status board/canvas.';
      document.getElementById('sched-attention').value = 'digest';
    }
    syncScheduleTriggerFields();
  });
  document.getElementById('schedule-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const modal = document.getElementById('schedule-modal');
    const errEl = document.getElementById('schedule-modal-error');
    errEl.classList.add('hidden');
    const bot_slug = modal.dataset.botSlug || state.activeBotSlug || 'lead';
    const trigger_type = document.getElementById('sched-trigger-type').value;
    const payload = {
      bot_slug,
      title: document.getElementById('sched-title').value.trim(),
      slug: document.getElementById('sched-slug').value.trim().toLowerCase(),
      trigger_type,
      cron_expr: document.getElementById('sched-cron-expr').value.trim(),
      timezone: document.getElementById('sched-timezone').value.trim() || 'UTC',
      interval_secs: Number(document.getElementById('sched-interval-secs').value) || 300,
      event: document.getElementById('sched-event-name').value,
      webhook_source: document.getElementById('sched-webhook-source').value.trim() || 'custom',
      webhook_secret: document.getElementById('sched-webhook-secret').value.trim() || undefined,
      predicate_command: document.getElementById('sched-predicate').value.trim() || undefined,
      project_hint: document.getElementById('sched-project-hint').value.trim() || undefined,
      prompt_template: document.getElementById('sched-prompt').value.trim(),
      attention: document.getElementById('sched-attention').value,
      enabled: true,
    };
    try {
      await apiFetch('/api/bot-schedules', { method: 'POST', body: JSON.stringify(payload) }, false);
      modal.classList.add('hidden');
      await refreshBotSchedules();
      if (state.view === 'bot' && state.activeBotSlug === bot_slug) await loadBotDetail(bot_slug);
      showToast(`Created automation "${payload.title}"`);
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  function openCanvasModal(ownerBot) {
    const owner = ownerBot || state.activeBotSlug || 'lead';
    document.getElementById('canvas-owner-badge').textContent = '@' + owner;
    document.getElementById('canvas-modal').dataset.ownerBot = owner;
    document.getElementById('canvas-modal-error').classList.add('hidden');
    document.getElementById('cv-title').value = '';
    const cvSlugEl = document.getElementById('cv-slug');
    cvSlugEl.value = '';
    cvSlugEl.dataset.userEdited = '0';
    document.getElementById('cv-desc').value = '';
    document.getElementById('cv-collabs').value = '';
    document.getElementById('cv-pinned').checked = true;
    document.getElementById('cv-html').value = `<div class="epicradle-card">
  <h2 style="margin:0 0 8px 0;">Live snapshot</h2>
  <div id="live-summary" class="muted">Waiting for live state…</div>
</div>
<script>
  window.epicradle.subscribe('board', (board) => {
    const el = document.getElementById('live-summary');
    if (!board || !board.counts) {
      el.textContent = 'Board unavailable';
      return;
    }
    const c = board.counts;
    el.textContent = 'Ready: ' + (c.ready || 0) + ' · Running: ' + (c.in_progress || 0) + ' · Review: ' + (c.in_review || 0) + ' · Done: ' + (c.done || 0);
  });
</script>`;
    document.getElementById('canvas-modal').classList.remove('hidden');
  }

  document.getElementById('close-canvas-modal').addEventListener('click', () => {
    document.getElementById('canvas-modal').classList.add('hidden');
  });
  document.getElementById('cv-slug').addEventListener('input', (e) => {
    e.target.dataset.userEdited = e.target.value.trim() ? '1' : '0';
  });
  document.getElementById('cv-title').addEventListener('input', (e) => {
    const slugEl = document.getElementById('cv-slug');
    if (slugEl.dataset.userEdited !== '1') {
      slugEl.value = slugifyTitle(e.target.value);
    }
  });
  document.getElementById('canvas-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const modal = document.getElementById('canvas-modal');
    const errEl = document.getElementById('canvas-modal-error');
    errEl.classList.add('hidden');
    const owner_bot = modal.dataset.ownerBot || state.activeBotSlug || 'lead';
    const collaborators = document.getElementById('cv-collabs').value
      .split(',')
      .map((s) => s.trim().toLowerCase())
      .filter(Boolean);
    const payload = {
      owner_bot,
      title: document.getElementById('cv-title').value.trim(),
      slug: document.getElementById('cv-slug').value.trim().toLowerCase(),
      description: document.getElementById('cv-desc').value.trim() || undefined,
      collaborators,
      pinned: document.getElementById('cv-pinned').checked,
      html: document.getElementById('cv-html').value,
    };
    try {
      const res = await apiFetch('/api/canvases', { method: 'POST', body: JSON.stringify(payload) }, false);
      modal.classList.add('hidden');
      state.activeCanvasSlug = res.canvas.slug;
      state.activeCanvasDetail = res.canvas;
      state.canvasEditMode = 'preview';
      await refreshCanvases();
      if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
      else renderView();
      showToast(`Created Living Canvas "${payload.title}"`);
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  function openBoardTaskModal(defaultOwnerBot = '') {
    const modal = document.getElementById('board-task-modal');
    const errEl = document.getElementById('board-task-modal-error');
    if (!modal) return;
    errEl.classList.add('hidden');
    document.getElementById('bt-title').value = '';
    document.getElementById('bt-id').value = '';
    document.getElementById('bt-desc').value = '';
    document.getElementById('bt-depends').value = '';
    document.getElementById('bt-criteria').value = '';
    document.getElementById('bt-review-required').checked = false;
    document.getElementById('bt-auto-run').checked = true;

    const projSel = document.getElementById('bt-project');
    projSel.innerHTML = '<option value="">Cross-Project (Convergence / Synthesis)</option>' +
      (state.projects || []).map((p) => `<option value="${esc(p.id)}">${esc(p.name)}</option>`).join('');
    if (state.activeProjectId && (state.projects || []).some((p) => p.id === state.activeProjectId)) {
      projSel.value = state.activeProjectId;
    }
    const botSel = document.getElementById('bt-owner-bot');
    botSel.innerHTML = (state.bots || []).map((b) => `<option value="${esc(b.slug)}">@${esc(b.slug)} (${esc(b.display_name)})</option>`).join('') || '<option value="lead">@lead</option>';
    if (defaultOwnerBot) botSel.value = defaultOwnerBot;
    const revSel = document.getElementById('bt-reviewer-bot');
    if (revSel) {
      revSel.innerHTML = '<option value="">Same as Owner Bot</option>' +
        (state.bots || []).map((b) => `<option value="${esc(b.slug)}">@${esc(b.slug)} (${esc(b.display_name)})</option>`).join('');
      revSel.value = '';
    }
    modal.classList.remove('hidden');
  }

  document.getElementById('close-board-task-modal').addEventListener('click', () => {
    document.getElementById('board-task-modal').classList.add('hidden');
  });
  document.getElementById('board-task-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const errEl = document.getElementById('board-task-modal-error');
    errEl.classList.add('hidden');
    const title = document.getElementById('bt-title').value.trim();
    const id = document.getElementById('bt-id').value.trim() || undefined;
    const description = document.getElementById('bt-desc').value.trim();
    const project = document.getElementById('bt-project').value.trim() || undefined;
    const owner_bot = document.getElementById('bt-owner-bot').value.trim() || 'lead';
    const reviewer_bot = (document.getElementById('bt-reviewer-bot') || {}).value || undefined;
    const agent_class = document.getElementById('bt-agent-class').value || 'coder';
    const depends_on = document.getElementById('bt-depends').value
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const acceptance_criteria = document.getElementById('bt-criteria').value
      .split('\n')
      .map((s) => s.trim())
      .filter(Boolean);
    const review_required = document.getElementById('bt-review-required').checked;
    const auto_run = document.getElementById('bt-auto-run').checked;
    try {
      await apiFetch('/api/board/tasks', {
        method: 'POST',
        body: JSON.stringify({
          auto_run,
          owner_bot,
          tasks: [{ id, title, description, project, owner_bot, reviewer_bot, agent_class, depends_on, acceptance_criteria, review_required }],
        }),
      }, false);
      document.getElementById('board-task-modal').classList.add('hidden');
      await refreshBoard();
      if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
      showToast(`Added task: ${title}`);
    } catch (err) {
      errEl.textContent = err.message;
      errEl.classList.remove('hidden');
    }
  });

  document.getElementById('bot-list').addEventListener('click', (e) => {
    const row = e.target.closest('[data-select-bot]');
    if (!row) return;
    selectBot(row.dataset.selectBot);
  });

  document.getElementById('nav-list').addEventListener('click', (e) => {
    const btn = e.target.closest('.nav-item');
    if (!btn) return;
    state.activeBotSlug = null;
    if (btn.dataset.view === 'inspector') return openInspector(state.inspectorTab);
    state.view = btn.dataset.view;
    updateChrome();
    renderView();
    if (state.view === 'board') refreshBoard();
    if (state.view === 'canvases') refreshCanvases();
  });

  const compactLayout = window.matchMedia('(max-width: 1040px)');
  const navButton = document.getElementById('toggle-nav');
  function toggleNav(open) {
    if (open && state.focusMode) applyFocusMode(false);
    if (open && state.drawerOpen) {
      state.drawerOpen = false;
      updateChrome();
    }
    document.body.classList.toggle('nav-open', open);
    navButton.setAttribute('aria-expanded', String(open));
  }
  navButton.addEventListener('click', () => toggleNav(!document.body.classList.contains('nav-open')));
  compactLayout.addEventListener('change', () => {
    toggleNav(false);
    state.drawerOpen = !compactLayout.matches;
    updateChrome();
    renderDrawer();
  });
  document.addEventListener('click', e => {
    if (document.body.classList.contains('nav-open') && !navButton.contains(e.target)) toggleNav(false);
  });
  document.getElementById('toggle-drawer-btn').addEventListener('click', () => {
    if (state.focusMode) {
      applyFocusMode(false);
      state.drawerOpen = false;
    }
    toggleNav(false);
    state.drawerOpen = !state.drawerOpen;
    updateChrome();
    if (state.drawerOpen) renderDrawer();
  });

  document.getElementById('drawer-tabs').addEventListener('click', (e) => {
    const btn = e.target.closest('[data-dtab]');
    if (!btn) return;
    state.drawerTab = btn.dataset.dtab;
    updateChrome();
    renderDrawer();
  });

  document.getElementById('drawer-body').addEventListener('click', async (e) => {
    const dirBtn = e.target.closest('[data-file-dir]');
    if (dirBtn) { loadProjectFiles(dirBtn.dataset.fileDir); return; }
    const fileBtn = e.target.closest('[data-file-read]');
    if (fileBtn) {
      try {
        const pid = state.activeProjectId;
        const result = await apiFetch(`/api/files/read?path=${encodeURIComponent(fileBtn.dataset.fileRead)}`);
        if (pid !== state.activeProjectId) return;
        state.selectedFileContent = result;
        renderDrawer();
      } catch (err) { showToast(err.message); }
      return;
    }
    const insBtn = e.target.closest('[data-insert-file]');
    if (insBtn) {
      const inp = document.getElementById('bot-chat-input') || document.getElementById('chat-input');
      if (inp) {
        inp.value += (inp.value && !inp.value.endsWith(' ') ? ' ' : '') + `@file:${insBtn.dataset.insertFile} `;
        inp.focus();
      }
      return;
    }
    if (e.target.closest('[data-capture]')) {
      try { await sessionAction('/checkpoint'); } catch (err) { showToast(err.message, true); }
      return;
    }
    const cpRefreshBtn = e.target.closest('[data-cp-refresh]');
    if (cpRefreshBtn) {
      await loadSessionCheckpoints(cpRefreshBtn.dataset.cpRefresh);
      return;
    }
    const cpPreviewBtn = e.target.closest('[data-cp-preview-seq]');
    if (cpPreviewBtn) {
      const sid = activeSessionId();
      const seq = Number(cpPreviewBtn.dataset.cpPreviewSeq);
      if (sid && seq > 0) {
        try {
          const key = sessionKey(state.activeProjectId, sid);
          const preview = await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/rewind-preview?at_seq=${seq}`), {}, false);
          state.timelinePreviewBySeq[`${key}:${seq}`] = preview || {};
          renderDrawer();
        } catch (err) { showToast(err.message, true); }
      }
      return;
    }
    const cpRewindBtn = e.target.closest('[data-cp-rewind-id]');
    if (cpRewindBtn) {
      const sid = activeSessionId();
      const originProjectId = state.activeProjectId;
      const cpId = cpRewindBtn.dataset.cpRewindId;
      const seq = cpRewindBtn.dataset.cpRewindSeq;
      if (!sid || !cpId) return;
      const confirmed = await openConfirmDialog({
        title: `Rewind to checkpoint #${seq}?`,
        message: 'Restores the files changed since this checkpoint. epiCradle first saves a checkpoint of the current files, so you can use Undo rewind afterwards.',
        confirmLabel: 'Rewind',
        danger: true,
      });
      if (!confirmed || originProjectId !== state.activeProjectId || sid !== activeSessionId()) return;
      try {
        const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/rewind`, {
          method: 'POST',
          body: JSON.stringify({ checkpoint_id: cpId }),
        });
        await refreshSnapshot(false);
        await loadSessionCheckpoints(sid);
        if (res && res.safety_checkpoint_id && Array.isArray(res.restored_files) && res.restored_files.length > 0) {
          const safetyId = res.safety_checkpoint_id;
          showActionToast(
            res.diff_summary || `Rewound to #${seq}.`,
            'Undo rewind',
            async () => {
              try {
                const undone = await apiFetch(
                  withProject(`/api/sessions/${encodeURIComponent(sid)}/rewind`, originProjectId),
                  { method: 'POST', body: JSON.stringify({ checkpoint_id: safetyId }) },
                  false
                );
                showToast(undone.diff_summary || 'Undid the rewind: files are back as they were');
                await refreshSnapshot(false);
                await loadSessionCheckpoints(sid);
              } catch (err) { showToast(err.message, true); }
            }
          );
        } else {
          showToast((res && res.diff_summary) || `Rewound to checkpoint #${seq}`);
        }
      } catch (err) { showToast(err.message, true); }
    }
  });

  document.getElementById('policy-mode-group').addEventListener('click', async (e) => {
    const btn = e.target.closest('[data-mode]');
    if (!btn) return;
    try {
      const mode = btn.dataset.mode;
      if (mode === 'auto' && !await openConfirmDialog({
        title: 'Enable Auto across projects?', message: 'epiCradle will automatically approve mutating tools in all eligible open projects.', confirmLabel: 'Enable Auto', danger: true,
      })) return;
      await apiFetch('/api/policy/mode', { method: 'POST', body: JSON.stringify({ mode, all_projects: true }) });
      await refreshSnapshot(false);
    } catch (err) { showToast(err.message); }
  });

  const pendingTrust = new Set();
  async function toggleWorkspaceTrust() {
    const pid = state.activeProjectId;
    const snapshot = activeSnapshot()?.policy_snapshot;
    if (!pid || !snapshot || pendingTrust.has(pid)) return;
    pendingTrust.add(pid);
    function showPending() {
      if (pid !== state.activeProjectId) return;
      const pending = String(pendingTrust.has(pid));
      document.getElementById('workspace-trust-card')?.setAttribute('aria-busy', pending);
      document.querySelectorAll('[data-action="workspace-trust"], #trust-toggle-btn')
        .forEach(el => el.setAttribute('aria-disabled', pending));
    }
    showPending();
    try {
      await apiFetch(withProject('/api/policy/trust', pid), {
        method: 'POST', body: JSON.stringify({ trusted: !snapshot.repo_trusted }),
      }, false);
      const refreshed = await refreshSnapshot(false, pid);
      if (pid === state.activeProjectId) {
        if (!refreshed) showToast('Trust update sent. Refresh to verify the current policy.', true, pid);
        else showToast(activeSnapshot()?.policy_snapshot?.repo_trusted ? 'Workspace trusted' : 'Workspace untrusted', false, pid);
      }
    } catch (err) { showToast(err.message, true, pid); }
    finally {
      pendingTrust.delete(pid);
      showPending();
    }
  }

  document.getElementById('trust-toggle-btn').addEventListener('click', toggleWorkspaceTrust);

  document.getElementById('refresh-btn').addEventListener('click', () => refreshSnapshot(true));

  const mainPanel = document.getElementById('main-panel');
  mainPanel.addEventListener('mousedown', e => {
    if (e.target.closest('[data-copy-selection]')) e.preventDefault();
  });
  mainPanel.addEventListener('click', async (e) => {
    const step = e.target.closest('[data-prompt-step]');
    if (step) return jumpPrompt(Number(step.dataset.promptStep));
    const starter = e.target.closest('[data-starter]');
    if (starter) {
      try { await handleSlashOrPrompt(starter.dataset.starter); } catch (err) { showToast(err.message); }
      return;
    }

    const attachBtn = e.target.closest('#composer-attach-btn');
    if (attachBtn) {
      const fileInp = document.getElementById('composer-image-file');
      if (fileInp) fileInp.click();
      return;
    }

    const rmImgBtn = e.target.closest('[data-remove-image]');
    if (rmImgBtn) {
      const idx = Number(rmImgBtn.dataset.removeImage);
      if (Number.isInteger(idx) && idx >= 0 && idx < state.pendingImages.length) {
        state.pendingImages.splice(idx, 1);
        renderView();
      }
      return;
    }

    const mentionBtn = e.target.closest('[data-mention-insert]');
    if (mentionBtn) {
      const inp = document.getElementById('bot-chat-input') || document.getElementById('chat-input');
      applyMentionSelection(inp, mentionBtn.dataset.mentionInsert);
      return;
    }

    if (e.target.closest('[data-action="workspace-trust"]')) return toggleWorkspaceTrust();
    const onboardBtn = e.target.closest('[data-onboard-action]');
    if (onboardBtn) {
      const act = onboardBtn.dataset.onboardAction;
      if (act === 'settings') {
        openSettingsModal();
      } else if (act === 'project') {
        openProjectModal();
      } else if (act === 'trust') {
        await toggleWorkspaceTrust();
      } else if (act === 'focus-input') {
        const inp = document.getElementById('chat-input');
        const s = activeSnapshot();
        if (inp) inp.focus();
      }
      return;
    }

    const compareEpicBtn = e.target.closest('[data-compare-epic]');
    if (compareEpicBtn) {
      await openCompareApproachesModal(compareEpicBtn.dataset.compareEpic);
      return;
    }

    const slashBtn = e.target.closest('[data-slash]');
    if (slashBtn) {
      const inp = document.getElementById('bot-chat-input') || document.getElementById('chat-input');
      const form = document.getElementById('bot-chat-form') || document.getElementById('chat-form');
      if (inp && form) {
        inp.value = slashBtn.dataset.slash;
        const popup = document.getElementById('slash-popup');
        if (popup) popup.classList.add('hidden');
        form.requestSubmit();
      }
      return;
    }

    const selectionBtn = e.target.closest('[data-copy-selection]');
    if (selectionBtn) {
      const reply = selectionBtn.closest('.msg-assistant').querySelector('.reply-body');
      const selection = window.getSelection();
      if (!selection?.isCollapsed && reply.contains(selection?.anchorNode) && reply.contains(selection?.focusNode)) {
        await copyToClipboard(selection.toString(), selectionBtn);
      } else showToast('Select text in this reply first.');
      return;
    }
    const copyCodeBtn = e.target.closest('[data-copy-code]');
    if (copyCodeBtn) {
      const text = state.codeCopyRegistry[copyCodeBtn.dataset.copyCode];
      if (text !== undefined) await copyToClipboard(text, copyCodeBtn);
      return;
    }

    const editTurnBtn = e.target.closest('[data-edit-turn-seq]');
    if (editTurnBtn) {
      const seq = Number(editTurnBtn.dataset.editTurnSeq);
      const mode = state.view === 'bot' ? 'bot' : 'chat';
      state.editingTurn = { mode, seq, draft: null };
      if (mode === 'bot') renderBotMessages(false);
      else {
        const sid = activeSessionId();
        if (sid) {
          delete state.rewindPreviews[`${sid}:${seq}`];
        }
        renderChatMessages(false);
        if (sid) {
          apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/rewind-preview?at_seq=${seq}`), {}, false)
            .then((preview) => {
              state.rewindPreviews[`${sid}:${seq}`] = preview;
              if (state.editingTurn && state.editingTurn.mode === 'chat' && state.editingTurn.seq === seq) {
                if (state.editingTurn.restoreCode === undefined) {
                  state.editingTurn.restoreCode = Boolean(preview && preview.has_changes);
                }
                renderChatMessages(false);
              }
            })
            .catch(() => {});
        }
      }
      const ta = document.getElementById('msg-edit-textarea');
      if (ta) {
        ta.focus();
        ta.setSelectionRange(ta.value.length, ta.value.length);
      }
      return;
    }

    if (e.target.id === 'msg-edit-restore-code' && state.editingTurn) {
      state.editingTurn.restoreCode = Boolean(e.target.checked);
      return;
    }

    if (e.target.id === 'msg-edit-cancel') {
      state.editingTurn = null;
      if (state.view === 'bot') renderBotMessages(false);
      else renderChatMessages(false);
      return;
    }

    const regenBtn = e.target.closest('[data-regen-turn-seq]');
    if (regenBtn) {
      const seq = Number(regenBtn.dataset.regenTurnSeq);
      const prompt = state.codeCopyRegistry[regenBtn.dataset.regenCode] || '';
      const mode = state.view === 'bot' ? 'bot' : 'chat';
      let restoreCode = false;
      if (mode === 'chat') {
        const sid = activeSessionId();
        if (sid) {
          try {
            const preview = await apiFetch(withProject(`/api/sessions/${encodeURIComponent(sid)}/rewind-preview?at_seq=${seq}`), {}, false);
            if (preview && preview.has_changes) {
              restoreCode = await openConfirmDialog({
                title: 'Restore files too?',
                message: `${preview.summary}\n\nRestore the files to how they were before this prompt, then regenerate?`,
                confirmLabel: 'Restore files and regenerate',
                danger: true,
              });
            }
          } catch (_) {}
        }
      }
      await submitEditedTurn(mode, seq, prompt, restoreCode);
      return;
    }

    const forkAppBtn = e.target.closest('[data-fork-approaches-seq]');
    if (forkAppBtn) {
      const sid = activeSessionId();
      const atSeq = Number(forkAppBtn.dataset.forkApproachesSeq);
      const raw = await openPromptDialog({
        title: 'Fork Parallel Worktrees',
        message: 'Fork 2-4 parallel isolated worktrees from this turn (semicolon-separated).',
        defaultValue: 'Approach A: minimal fix; Approach B: structural refactor',
        confirmLabel: 'Launch Worktrees',
      });
      if (sid && raw) {
        const parts = raw.split(';').map((s) => s.trim()).filter(Boolean).slice(0, 4);
        if (parts.length > 0) {
          try {
            const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/fork-approaches`, {
              method: 'POST',
              body: JSON.stringify({
                at_seq: atSeq,
                approaches: parts.map((p, idx) => ({ label: `Approach ${idx + 1}: ${p.slice(0, 36)}`, prompt: p })),
              }),
            });
            showToast(`Launched ${(res.tasks || []).length} isolated worktree tasks (${res.epic_id})`);
            state.view = 'board';
            await refreshBoard();
            renderView();
          } catch (err) { showToast(err.message, true); }
        }
      }
      return;
    }

    const forkTurnBtn = e.target.closest('[data-fork-turn-seq]');
    if (forkTurnBtn) {
      const sid = activeSessionId();
      const atSeq = Number(forkTurnBtn.dataset.forkTurnSeq);
      if (sid && atSeq > 0) {
        try {
          const forked = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/fork`, {
            method: 'POST',
            body: JSON.stringify({ at_seq: atSeq }),
          });
          state.sessionsByProject[state.activeProjectId] = forked.id;
          await refreshSnapshot(false);
          showToast(`Forked the chat at #${atSeq}: files were not touched.`);
        } catch (err) { showToast(err.message, true); }
      }
      return;
    }

    if (e.target.id === 'toggle-chat-search-btn') {
      state.chatSearchOpen = !state.chatSearchOpen;
      if (!state.chatSearchOpen) state.chatSearchQuery = '';
      renderView();
      if (state.chatSearchOpen) {
        const inp = document.getElementById('chat-search-input');
        if (inp) inp.focus();
      }
      return;
    }
    if (e.target.id === 'chat-search-close') {
      state.chatSearchOpen = false;
      state.chatSearchQuery = '';
      renderView();
      return;
    }
    if (e.target.id === 'export-chat-btn') {
      exportActiveConversationMarkdown();
      return;
    }
    if (e.target.id === 'jump-bottom-btn') {
      const box = document.getElementById('bot-scroll') || document.getElementById('chat-scroll');
      if (box) box.scrollTo({ top: box.scrollHeight, behavior: 'smooth' });
      return;
    }

    const apNavBtn = e.target.closest('[data-approval-nav]');
    if (apNavBtn) {
      const dir = apNavBtn.dataset.approvalNav === 'prev' ? -1 : 1;
      let rawList = [];
      if (state.view === 'bot') {
        const slug = state.activeBotSlug;
        const detail = slug ? state.botDetailsBySlug[slug] : null;
        rawList = [
          ...(state.botApprovals || []).map((a) => Object.assign({}, a, { project_id: '__bots__' })),
          ...((detail && detail.worker_approvals) || []),
        ];
      } else {
        rawList = activeApprovals();
      }
      const sorted = sortApprovalsFifo(rawList);
      if (sorted.length > 0) {
        const curIdx = sorted.findIndex((x) => x.call_id === state.focusedApprovalCallId);
        const base = curIdx >= 0 ? curIdx : 0;
        const nextIdx = (base + dir + sorted.length) % sorted.length;
        state.focusedApprovalCallId = sorted[nextIdx].call_id;
        if (state.view === 'bot') renderBotApprovals();
        else renderApprovalBanner();
      }
      return;
    }

    const trustBtn = e.target.closest('[data-trust-project]');
    if (trustBtn) {
      const tPid = trustBtn.dataset.trustProject;
      const tName = trustBtn.dataset.trustName || tPid;
      trustBtn.disabled = true;
      try {
        await apiFetch(withProject('/api/policy/trust', tPid), {
          method: 'POST',
          body: JSON.stringify({ trusted: true }),
        }, false);
        showToast(`Trusted workspace: ${tName}`);
        await refreshSnapshot(false, tPid);
        await refreshBots();
        await refreshAttention();
        if (state.view === 'bot' && state.activeBotSlug) {
          await loadBotDetail(state.activeBotSlug);
        }
      } catch (err) {
        trustBtn.disabled = false;
        showToast(err.message, true);
      }
      return;
    }

    const apBtn = e.target.closest('[data-approve-call]');
    if (apBtn) {
      const projectId = apBtn.dataset.approveProject || state.activeProjectId;
      const fromBanner = Boolean(apBtn.closest('#approval-banner-host'));
      let denyReason = '';
      if (apBtn.dataset.denyReason) {
        const typed = await openPromptDialog({
          title: 'Deny with a reason',
          message: 'Tell the model why. It reads this with the denial and can change its approach.',
          placeholder: 'For example: use the existing helper instead',
          confirmLabel: 'Deny',
        });
        if (typed === null || typed === undefined) return;
        denyReason = typed.trim();
      }
      if (!projectId || (fromBanner && state.activeProjectId !== projectId)) return;
      const cardEl = apBtn.closest('.approval-banner, .card, .board-inline-approval');
      const siblingBtns = cardEl ? Array.from(cardEl.querySelectorAll('[data-approve-call]')) : [apBtn];
      for (const b of siblingBtns) b.disabled = true;
      const resolvedCallId = apBtn.dataset.approveCall;
      try {
        const url = withProject(`/api/approvals/${encodeURIComponent(resolvedCallId)}/resolve`, projectId);
        await apiFetch(url, {
          method: 'POST',
          body: JSON.stringify(denyReason
            ? { decision: apBtn.dataset.decision, reason: denyReason }
            : { decision: apBtn.dataset.decision }),
        }, false);
        if (fromBanner && state.activeProjectId === projectId && document.activeElement === document.body) {
          document.getElementById('chat-input')?.focus({ preventScroll: true });
        }
        if (state.focusedApprovalCallId === resolvedCallId) {
          state.focusedApprovalCallId = null;
        }
        refreshBots();
        refreshBoard();
        refreshAttention();
        if (state.view === 'bot' && state.activeBotSlug) {
          await loadBotDetail(state.activeBotSlug);
        }
      } catch (err) {
        for (const b of siblingBtns) b.disabled = false;
        if (fromBanner && document.activeElement === document.body) apBtn.focus();
        showToast(err.message, true);
      }
      return;
    }

    if (e.target.id === 'chat-rename-btn') {
      const activeSess = activeSessionObj();
      if (!activeSess) return;
      const next = await openPromptDialog({
        title: 'Rename chat',
        message: 'Enter a new name for this chat.',
        defaultValue: activeSess.title || '',
        confirmLabel: 'Rename',
      });
      if (next && next.trim()) {
        try {
          await apiFetch(`/api/sessions/${encodeURIComponent(activeSess.id)}/rename`, {
            method: 'POST',
            body: JSON.stringify({ title: next.trim() }),
          });
          await refreshSnapshot(false);
        } catch (err) { showToast(err.message); }
      }
      return;
    }
    if (e.target.id === 'chat-new-btn') {
      try { await handleSlashOrPrompt('/new'); } catch (err) { showToast(err.message); }
      return;
    }
    if (e.target.id === 'chat-rewind-btn') {
      try { await handleSlashOrPrompt('/rewind'); } catch (err) { showToast(err.message); }
      return;
    }
    if (e.target.id === 'chat-meter-pill') return editRecord('budget');
    const add = e.target.closest('[data-record]');
    if (add) return editRecord(add.dataset.record);
    if (e.target.closest('#chat-session-model-btn')) {
      const ctx = activeComposerContext();
      if (ctx.mode !== 'bot' && !ctx.sid) {
        try {
          const created = await apiFetch('/api/sessions', { method: 'POST', body: JSON.stringify({ title: 'New chat' }) });
          state.sessionsByProject[state.activeProjectId] = created.id;
          await refreshSnapshot(false);
        } catch (err) { showToast(err.message); return; }
      }
      state.sessionModelEditorOpen = !state.sessionModelEditorOpen;
      if (state.sessionModelEditorOpen) {
        const latestCtx = activeComposerContext();
        discoverMissingProvidersForSpecs([latestCtx.effOrch, latestCtx.effWorker]);
        if (state.discoveredModels.length === 0) refreshDiscoveredModels(true);
      }
      renderView();
      return;
    }
    if (e.target.id === 'session-model-match-primary') {
      const orch = readProviderModelValue('sess-prov-orch', 'sess-cls-orch', 'sess-cls-orch-custom');
      if (!orch) {
        showToast('Select an Orchestrator provider and model first', true);
        return;
      }
      const orchProv = parseModelSpecClient(orch).provider;
      syncProviderModelPair(
        document.getElementById('sess-prov-coder'),
        document.getElementById('sess-cls-coder'),
        document.getElementById('sess-cls-coder-custom'),
        document.getElementById('sess-status-coder'),
        orch,
        {
          inheritFromProv: orchProv,
          inheritProviderLabel: inheritProviderLabelText(orchProv),
        }
      );
      showToast('Matched Worker to Orchestrator');
      return;
    }
    if (e.target.id === 'session-model-close') {
      state.sessionModelEditorOpen = false;
      renderView();
      return;
    }
    if (e.target.id === 'session-model-reset') {
      const ctx = activeComposerContext();
      if (ctx.mode === 'bot' && ctx.slug) {
        try {
          state.sessionModelEditorOpen = false;
          await applyComposerModelUpdate(ctx, ctx.globalOrch, {}, `Reset @${ctx.slug} to global defaults`);
        } catch (err) { showToast(err.message, true); }
      } else if (ctx.sid && ctx.globalOrch) {
        try {
          state.sessionModelEditorOpen = false;
          await applyComposerModelUpdate(ctx, ctx.globalOrch, {}, 'This chat now uses the default models');
        } catch (err) { showToast(err.message); }
      }
      return;
    }
    if (e.target.id === 'chat-refresh-models-btn') {
      const provSel = document.getElementById('chat-provider-select');
      const pid = provSel ? provSel.value.trim().toLowerCase() : '';
      if (pid) {
        discoverModelsForProvider(pid, false);
      } else {
        refreshDiscoveredModels(false);
      }
      return;
    }
    if (e.target.id === 'chat-add-key-btn') {
      const provSel = document.getElementById('chat-provider-select');
      const pid = provSel ? provSel.value.trim().toLowerCase() : '';
      await openSettingsModal(pid || null);
      return;
    }
    if (e.target.id === 'chat-save-default-btn') {
      const ctx = activeComposerContext();
      const curComposer = readProviderModelValue('chat-provider-select', 'chat-model-select', 'chat-model-custom');
      const primary = curComposer || ctx.primaryModel;
      if (!primary) {
        showToast('Select a provider and model first', true);
        return;
      }
      const effOrch = primary;
      const distinctWorker = ctx.overrideClasses && ctx.overrideClasses.coder && ctx.overrideClasses.coder !== effOrch
        ? ctx.overrideClasses.coder
        : (ctx.effWorker && ctx.effWorker !== effOrch ? ctx.effWorker : null);
      const payload = {
        model: effOrch,
        model_classes: {
          orchestrator: effOrch,
          coder: distinctWorker,
          lite: ctx.overrideClasses.lite || ctx.globalClasses.lite,
          reviewer: ctx.overrideClasses.reviewer || ctx.globalClasses.reviewer,
          custom: ctx.globalClasses.custom,
        },
      };
      try {
        await apiFetch('/api/settings', { method: 'POST', body: JSON.stringify(payload) }, false);
        await refreshSnapshot(false);
        if (ctx.mode === 'bot' && ctx.slug) {
          await refreshBots(false);
          await loadBotDetail(ctx.slug);
        }
        showToast(`Saved global default: ${effOrch}`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'bot-edit-btn' && state.activeBotSlug) {
      openBotModal(state.activeBotSlug);
      return;
    }
    if (e.target.id === 'bot-routing-btn') {
      openSettingsModal();
      return;
    }
    if (e.target.id === 'bot-empty-open-settings') {
      openSettingsModal();
      return;
    }
    if (e.target.id === 'bot-wake-btn' && state.activeBotSlug) {
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/wake`, { method: 'POST', body: '{}' }, false);
        showToast(`Woke @${state.activeBotSlug}`);
        await loadBotDetail(state.activeBotSlug);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const botStarter = e.target.closest('[data-bot-starter]');
    if (botStarter && state.activeBotSlug) {
      const promptTxt = botStarter.dataset.botStarter;
      const inp = document.getElementById('bot-chat-input');
      if (inp) inp.value = promptTxt;
      const form = document.getElementById('bot-chat-form');
      if (form) form.requestSubmit();
      return;
    }
    if (e.target.id === 'bot-refresh-btn' && state.activeBotSlug) {
      await loadBotDetail(state.activeBotSlug);
      await refreshBots();
      return;
    }
    if (e.target.id === 'bot-clear-signals-btn' && state.activeBotSlug) {
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/signals/clear`, { method: 'POST', body: '{}' }, false);
        await loadBotDetail(state.activeBotSlug);
        await refreshBots();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'bot-cleanup-btn' && state.activeBotSlug) {
      try {
        const res = await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/cleanup`, { method: 'POST', body: '{}' }, false);
        await loadBotDetail(state.activeBotSlug);
        await refreshBots();
        showToast(`Archived ${res.archived_count || 0} finished worker chat(s)`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const subTabBtn = e.target.closest('[data-bot-subtab]');
    if (subTabBtn) {
      state.botSubTab = subTabBtn.dataset.botSubtab;
      renderView();
      return;
    }
    if (e.target.closest('[data-open-board]')) {
      state.activeBotSlug = null;
      state.view = 'board';
      updateChrome();
      renderView();
      refreshBoard();
      return;
    }
    const modePill = e.target.closest('[data-board-mode]');
    if (modePill) {
      state.boardMode = modePill.dataset.boardMode;
      renderView();
      return;
    }
    if (e.target.id === 'board-autodrive-btn') {
      const cur = Boolean(state.boardData && state.boardData.auto_drive);
      try {
        await apiFetch('/api/board/settings', { method: 'POST', body: JSON.stringify({ auto_drive: !cur }) }, false);
        await refreshBoard();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const runOneBtn = e.target.closest('[data-board-run-one]');
    if (e.target.id === 'board-run-ready-btn' || runOneBtn) {
      try {
        const bodyObj = runOneBtn ? { task_id: runOneBtn.dataset.boardRunOne } : {};
        const res = await apiFetch('/api/board/run', { method: 'POST', body: JSON.stringify(bodyObj) }, false);
        await refreshBoard();
        showToast(`Dispatched ${res.started_count || 0} Ready task(s)`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'board-clear-done-btn') {
      try {
        const res = await apiFetch('/api/board/clear-done', { method: 'POST', body: '{}' }, false);
        await refreshBoard();
        showToast(`Cleared ${res.removed_count || 0} completed task(s)`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.closest('[data-toggle-playbook]')) {
      state.playbookOpen = !state.playbookOpen;
      renderView();
      return;
    }
    if (e.target.id === 'save-playbook-btn' && state.activeBotSlug) {
      const text = (document.getElementById('bot-playbook-text') || {}).value || '';
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/playbook`, {
          method: 'POST',
          body: JSON.stringify({ playbook: text }),
        }, false);
        await loadBotDetail(state.activeBotSlug);
        showToast(`Saved @${state.activeBotSlug} playbook`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const todoPromBtn = e.target.closest('[data-todo-promote]');
    if (todoPromBtn && state.activeBotSlug) {
      try {
        const res = await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/todos/${encodeURIComponent(todoPromBtn.dataset.todoPromote)}/update`, {
          method: 'POST',
          body: JSON.stringify({ promote_to_board: true }),
        }, false);
        await refreshBoard();
        await loadBotDetail(state.activeBotSlug);
        showToast(`Promoted todo to Board task ${(res.board_task && res.board_task.id) || ''}`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const todoDelBtn = e.target.closest('[data-todo-delete]');
    if (todoDelBtn && state.activeBotSlug) {
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/todos/${encodeURIComponent(todoDelBtn.dataset.todoDelete)}/delete`, {
          method: 'POST',
          body: '{}',
        }, false);
        await loadBotDetail(state.activeBotSlug);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'open-schedule-modal-btn') {
      openScheduleModal(state.activeBotSlug || 'lead');
      return;
    }
    const schedTickBtn = e.target.closest('[data-sched-tick]');
    if (schedTickBtn) {
      try {
        const res = await apiFetch(`/api/bot-schedules/${encodeURIComponent(schedTickBtn.dataset.schedTick)}/tick`, {
          method: 'POST',
          body: JSON.stringify({ force: true }),
        }, false);
        await refreshBotSchedules();
        if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
        showToast((res.run && res.run.summary) || 'Schedule triggered');
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const schedToggleBtn = e.target.closest('[data-sched-toggle]');
    if (schedToggleBtn) {
      const enabled = schedToggleBtn.dataset.schedEnabled !== '1';
      try {
        await apiFetch(`/api/bot-schedules/${encodeURIComponent(schedToggleBtn.dataset.schedToggle)}/update`, {
          method: 'POST',
          body: JSON.stringify({ enabled }),
        }, false);
        await refreshBotSchedules();
        if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const schedDelBtn = e.target.closest('[data-sched-delete]');
    if (schedDelBtn) {
      const confirmed = await openConfirmDialog({
        title: 'Delete Scheduled Automation?',
        message: 'This recurring schedule will stop firing immediately.',
        confirmLabel: 'Delete Schedule',
        danger: true,
      });
      if (!confirmed) return;
      try {
        await apiFetch(`/api/bot-schedules/${encodeURIComponent(schedDelBtn.dataset.schedDelete)}/delete`, {
          method: 'POST',
          body: '{}',
        }, false);
        await refreshBotSchedules();
        if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
        showToast('Schedule deleted');
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.closest('[data-open-canvas-modal]')) {
      openCanvasModal(state.activeBotSlug || 'lead');
      return;
    }
    if (e.target.id === 'canvases-refresh-btn') {
      await refreshCanvases();
      if (state.activeCanvasSlug) await loadCanvasDetail(state.activeCanvasSlug);
      return;
    }
    const canvasAskBtn = e.target.closest('[data-canvas-ask-build]');
    if (canvasAskBtn) {
      const targetBot = canvasAskBtn.dataset.canvasAskBuild || state.activeBotSlug || 'lead';
      const promptMsg = 'Create a comprehensive live Living Canvas (`canvas_create`) pinned for mission telemetry. Bind `window.epicradle.subscribe("board", ...)` and `window.epicradle.subscribe("bots", ...)` with KPI cards, active epics progress, sparklines, and interactive `epicradle.act(...)` action buttons.';
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(targetBot)}/prompt`, {
          method: 'POST',
          body: JSON.stringify({ prompt: promptMsg }),
        }, false);
        showToast(`Asked @${targetBot} to build a live Living Canvas`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const selCanvasBtn = e.target.closest('[data-select-canvas]');
    if (selCanvasBtn) {
      state.canvasError = '';
      await loadCanvasDetail(selCanvasBtn.dataset.selectCanvas, null, false);
      return;
    }
    const canvasModePill = e.target.closest('[data-canvas-mode]');
    if (canvasModePill) {
      state.canvasEditMode = canvasModePill.dataset.canvasMode;
      renderView();
      return;
    }
    if (e.target.id === 'canvas-dismiss-err') {
      state.canvasError = '';
      renderView();
      return;
    }
    if (e.target.id === 'canvas-save-source-btn' && state.activeCanvasSlug) {
      const html = (document.getElementById('canvas-source-editor') || {}).value || '';
      try {
        const res = await apiFetch(`/api/canvases/${encodeURIComponent(state.activeCanvasSlug)}/update`, {
          method: 'POST',
          body: JSON.stringify({ html, summary: 'Edited HTML in Mission Control' }),
        }, false);
        state.activeCanvasDetail = res.canvas;
        state.canvasEditMode = 'preview';
        await refreshCanvases();
        renderView();
        showToast(`Saved canvas v${res.canvas.version}`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'canvas-save-data-btn' && state.activeCanvasSlug) {
      const raw = (document.getElementById('canvas-data-editor') || {}).value || '{}';
      try {
        const parsed = JSON.parse(raw);
        await apiFetch(`/api/canvases/${encodeURIComponent(state.activeCanvasSlug)}/data`, {
          method: 'POST',
          body: JSON.stringify({ data: parsed, replace: true }),
        }, false);
        await loadCanvasDetail(state.activeCanvasSlug, null, false);
        showToast('Updated canvas live JSON data');
      } catch (err) { showToast('Invalid JSON or update failed: ' + err.message, true); }
      return;
    }
    if (e.target.id === 'canvas-rollback-btn' && state.activeCanvasSlug) {
      const sel = document.getElementById('canvas-rev-select');
      const ver = sel ? Number(sel.value) : 0;
      if (!ver) return;
      try {
        const res = await apiFetch(`/api/canvases/${encodeURIComponent(state.activeCanvasSlug)}/rollback`, {
          method: 'POST',
          body: JSON.stringify({ version: ver }),
        }, false);
        state.activeCanvasDetail = res.canvas;
        await refreshCanvases();
        renderView();
        showToast(`Rolled back to v${ver} (now v${res.canvas.version})`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'canvas-pin-btn' && state.activeCanvasDetail) {
      try {
        const res = await apiFetch(`/api/canvases/${encodeURIComponent(state.activeCanvasDetail.slug)}/update`, {
          method: 'POST',
          body: JSON.stringify({ pinned: !state.activeCanvasDetail.pinned }),
        }, false);
        state.activeCanvasDetail = res.canvas;
        await refreshCanvases();
        renderView();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'canvas-export-btn' && state.activeCanvasDetail) {
      const cv = state.activeCanvasDetail;
      const snapshotJson = JSON.stringify(cv.data || {}).replace(/</g, '\\u003c');
      const liveStateJson = JSON.stringify(buildCanvasLiveState()).replace(/</g, '\\u003c');
      const exportCss = `:root{--bg:#0c0f16;--panel:#131823;--panel-2:#1a2130;--border:#273146;--text:#e8edf7;--muted:#93a1bc;--accent:#5ba4ff;--ok:#3cd070;--warn:#f5b942;--err:#ff6b6b;--mono:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;--sans:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;}*{box-sizing:border-box;}html,body{margin:0;padding:16px;background:var(--bg);color:var(--text);font-family:var(--sans);font-size:13.5px;line-height:1.5;}.mono{font-family:var(--mono);}.muted{color:var(--muted);}.epicradle-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(220px,1fr));gap:12px;}.epicradle-card{background:var(--panel);border:1px solid var(--border);border-radius:10px;padding:12px 14px;}.epicradle-kpi-label{font-size:11px;text-transform:uppercase;letter-spacing:0.06em;color:var(--muted);}.epicradle-kpi{font-size:24px;font-weight:700;margin-top:4px;}.epicradle-badge{display:inline-flex;align-items:center;gap:4px;padding:2px 8px;border-radius:999px;font-size:11px;font-weight:600;border:1px solid var(--border);background:var(--panel-2);color:var(--text);}.epicradle-badge.ok{color:var(--ok);border-color:rgba(60,208,112,0.35);}.epicradle-badge.warn{color:var(--warn);border-color:rgba(245,185,66,0.35);}.epicradle-badge.err{color:var(--err);border-color:rgba(255,107,107,0.35);}.epicradle-badge.accent{color:var(--accent);border-color:rgba(91,164,255,0.35);}.epicradle-table{width:100%;border-collapse:collapse;font-size:12.5px;}.epicradle-table th,.epicradle-table td{text-align:left;padding:7px 9px;border-bottom:1px solid var(--border);}.epicradle-table th{color:var(--muted);font-size:11px;text-transform:uppercase;letter-spacing:0.05em;}.epicradle-bar{width:100%;height:8px;background:var(--panel-2);border-radius:999px;overflow:hidden;border:1px solid var(--border);}.epicradle-bar>span{display:block;height:100%;background:linear-gradient(90deg,var(--accent),var(--ok));}.epicradle-btn{background:var(--panel-2);color:var(--text);border:1px solid var(--border);border-radius:7px;padding:5px 10px;font-size:12px;font-weight:600;}`;
      const sdkShim = `(function(){const d=${snapshotJson};const s=${liveStateJson};const c={data:d,state:s,subscribe(t,fn){if(typeof fn==='function'){const k=String(t||'*');if(k==='data')fn(d,s,d);else if(k==='*')fn(s,s,d);else if(Object.prototype.hasOwnProperty.call(s,k))fn(s[k],s,d);}return()=>{}},act(){return Promise.reject(new Error('Offline export snapshot'))},escape(v){return String(v==null?'':v).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;').replace(/'/g,'&#39;')},sparkline(vals,o){const a=Array.isArray(vals)?vals.map(Number).filter(Number.isFinite):[];const w=Number((o&&o.width)||140),h=Number((o&&o.height)||34),st=String((o&&o.color)||'var(--accent)');if(!a.length)return '<svg width="'+w+'" height="'+h+'"></svg>';const mn=Math.min.apply(null,a),mx=Math.max.apply(null,a),sp=mx-mn||1;const pts=a.map((v,i)=>{const x=a.length===1?w/2:(i/(a.length-1))*(w-4)+2;const y=h-4-((v-mn)/sp)*(h-8);return x.toFixed(1)+','+y.toFixed(1);}).join(' ');return '<svg width="'+w+'" height="'+h+'" viewBox="0 0 '+w+' '+h+'" fill="none"><polyline stroke="'+st+'" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" points="'+pts+'"/></svg>';}};window.epicradle=c;})();`;
      const htmlOut = `<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>${esc(cv.title)}</title><style>${exportCss}</style></head><body><script>${sdkShim}</script>${cv.html || ''}</body></html>`;
      const blob = new Blob([htmlOut], { type: 'text/html;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `${cv.slug}-v${cv.version}.html`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      return;
    }
    if (e.target.id === 'canvas-delete-btn' && state.activeCanvasSlug) {
      const confirmed = await openConfirmDialog({
        title: `Delete "${state.activeCanvasSlug}"?`,
        message: 'This Living Canvas and its saved layout will be removed.',
        confirmLabel: 'Delete Canvas',
        danger: true,
      });
      if (!confirmed) return;
      try {
        const dead = state.activeCanvasSlug;
        await apiFetch(`/api/canvases/${encodeURIComponent(dead)}/delete`, { method: 'POST', body: '{}' }, false);
        state.activeCanvasSlug = null;
        state.activeCanvasDetail = null;
        await refreshCanvases();
        if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
        else renderView();
        showToast(`Deleted canvas "${dead}"`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const reworkBtn = e.target.closest('[data-board-rework]');
    if (reworkBtn) {
      const fb = await openPromptDialog({
        title: 'Request Rework',
        message: 'Reviewer feedback for rework (re-queues the task to Ready with feedback attached):',
        defaultValue: '',
        placeholder: 'e.g. Add edge-case tests for empty arrays',
        confirmLabel: 'Re-queue Task',
      });
      if (fb && fb.trim()) {
        try {
          await apiFetch(`/api/board/tasks/${encodeURIComponent(reworkBtn.dataset.boardRework)}/update`, {
            method: 'POST',
            body: JSON.stringify({ rework_feedback: fb.trim() }),
          }, false);
          await refreshBoard();
          if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
        } catch (err) { showToast(err.message, true); }
      }
      return;
    }
    if (e.target.id === 'board-new-task-btn') {
      openBoardTaskModal(state.view === 'bot' ? (state.activeBotSlug || '') : state.boardFilterBot);
      return;
    }
    if (e.target.id === 'board-refresh-btn') {
      await refreshBoard();
      return;
    }
    const completeBtn = e.target.closest('[data-board-complete]');
    if (completeBtn) {
      try {
        const res = await apiFetch(`/api/board/tasks/${encodeURIComponent(completeBtn.dataset.boardComplete)}/update`, {
          method: 'POST',
          body: JSON.stringify({ column: 'done' }),
        }, false);
        await refreshBoard();
        await refreshAttention();
        if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
        if (res.requeued) {
          showToast(`Patch conflict detected — task requeued with conflict hunks`, true);
        } else if (Array.isArray(res.applied_files) && res.applied_files.length > 0) {
          showToast(`Approved & landed patch (${res.applied_files.length} file(s))`);
        }
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'att-refresh-btn') {
      await refreshAttention();
      return;
    }
    const loadDiffBtn = e.target.closest('[data-load-att-diff]');
    if (loadDiffBtn) {
      const tid = loadDiffBtn.dataset.loadAttDiff;
      try {
        const res = await apiFetch(`/api/board/tasks/${encodeURIComponent(tid)}/patch`, {}, false);
        state.expandedAttentionDiffs[tid] = res.patch || '';
        renderView();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const hit = e.target.closest('[data-hit]');
    if (hit) {
      const pid = state.activeProjectId;
      const sid = hit.dataset.hit;
      await loadSessionEvents(sid, pid);
      if (!hit.isConnected || state.activeProjectId !== pid) return;
      state.sessionsByProject[pid] = sid;
      state.scrubSeq = Number(hit.dataset.seq);
      state.pendingImages = [];
      state.selectedCrewmateSlug = '';
      updateChrome();
      renderView();
      renderDrawer();
      return;
    }
    const inspTabBtn = e.target.closest('[data-inspector-tab]');
    if (inspTabBtn) {
      openInspector(inspTabBtn.dataset.inspectorTab);
      return;
    }
    const knowPromBtn = e.target.closest('[data-know-promote]');
    if (knowPromBtn) {
      try {
        await apiFetch(`/api/knowledge/${encodeURIComponent(knowPromBtn.dataset.knowPromote)}/promote`, {
          method: 'POST',
          body: JSON.stringify({ tier: knowPromBtn.dataset.knowTier || 'verified' }),
        }, false);
        await refreshKnowledge();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const knowDelBtn = e.target.closest('[data-know-delete]');
    if (knowDelBtn) {
      try {
        await apiFetch(`/api/knowledge/${encodeURIComponent(knowDelBtn.dataset.knowDelete)}/delete`, {
          method: 'POST',
          body: '{}',
        }, false);
        await refreshKnowledge();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const liveWorkerBtn = e.target.closest('[data-live-worker-task]');
    if (liveWorkerBtn) {
      openWorkerInspector(liveWorkerBtn.dataset.liveWorkerTask);
      return;
    }
    const selBotLink = e.target.closest('[data-select-bot]');
    if (selBotLink) {
      await selectBot(selBotLink.dataset.selectBot);
      return;
    }
    const retryBtn = e.target.closest('[data-board-retry]');
    if (retryBtn) {
      try {
        await apiFetch(`/api/board/tasks/${encodeURIComponent(retryBtn.dataset.boardRetry)}/update`, {
          method: 'POST',
          body: JSON.stringify({ retry: true }),
        }, false);
        await refreshBoard();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const delBtn = e.target.closest('[data-board-delete]');
    if (delBtn) {
      try {
        await apiFetch(`/api/board/tasks/${encodeURIComponent(delBtn.dataset.boardDelete)}/delete`, {
          method: 'POST',
          body: '{}',
        }, false);
        await refreshBoard();
        if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    const worker = e.target.closest('[data-worker-activity]');
    if (worker) return inspectWorker(worker);
    const inspectBotTask = e.target.closest('[data-inspect-bot-task]');
    if (inspectBotTask) {
      const targetProj = inspectBotTask.dataset.projectId;
      const targetSess = inspectBotTask.dataset.inspectBotTask;
      state.activeBotSlug = null;
      state.view = 'chat';
      if (targetProj) {
        setProject(targetProj);
        state.sessionsByProject[targetProj] = targetSess;
      }
      await refreshSnapshot(false, targetProj || state.activeProjectId);
      if (targetSess) await loadSessionEvents(targetSess, targetProj || state.activeProjectId);
      updateChrome();
      renderView();
      return;
    }
    if (e.target.id === 'bot-stop-btn' || e.target.id === 'chat-stop-btn') {
      await stopActiveGeneration();
      return;
    }
    if (e.target.id === 'session-model-save-global') {
      const ctx = activeComposerContext();
      if (ctx.mode !== 'bot' && !ctx.sid) return;
      const resolved = readSessionClassFormPayload();
      if (!resolved) {
        showToast('Select a provider and model for at least one class', true);
        return;
      }
      try {
        state.sessionModelEditorOpen = false;
        await applyComposerModelUpdate(ctx, resolved.primary, resolved.classes, null);
        await apiFetch('/api/settings', {
          method: 'POST',
          body: JSON.stringify({ model: resolved.primary, model_classes: resolved.classes }),
        }, false);
        await refreshSnapshot(false);
        if (ctx.mode === 'bot' && ctx.slug) {
          await refreshBots(false);
          await loadBotDetail(ctx.slug);
        }
        showToast(`Saved global & ${ctx.targetLabel} model defaults: ${resolved.primary}`);
      } catch (err) { showToast(err.message, true); }
      return;
    }

    const command = e.target.closest('[data-project-command]');
    if (command) {
      try { await handleSlashOrPrompt(command.dataset.projectCommand); }
      catch (err) { showToast(err.message, true); }
      return;
    }
    const actBtn = e.target.closest('[data-action]');
    if (!actBtn) return;
    const action = actBtn.dataset.action;
    try {
      if (action === 'resolve-card') {
        const pid = actBtn.dataset.projectId || state.activeProjectId;
        await apiFetch(withProject(`/api/cards/${encodeURIComponent(actBtn.dataset.cardId)}/resolve`, pid), {
          method: 'POST', body: JSON.stringify({ choice: actBtn.dataset.choice }),
        }, false);
        await Promise.all([refreshSnapshot(false, pid), refreshAttention()]);
      } else if (action === 'fetch-briefing') {
        const pid = state.activeProjectId;
        const res = await apiFetch('/api/briefing');
        if (pid !== state.activeProjectId) return;
        state.briefingMd = res.markdown;
        renderView();
      } else if (action === 'close-briefing') {
        state.briefingMd = null;
        renderView();
      } else if (action === 'focus-crewmate') {
        state.selectedCrewmateSlug = actBtn.dataset.slug;
        state.sessionsByProject[state.activeProjectId] = actBtn.dataset.sessionId;
        state.view = 'chat';
        await loadSessionEvents(actBtn.dataset.sessionId);
        updateChrome();
        renderView();
      } else if (action === 'promote-memory') {
        const pid = state.activeProjectId;
        if (!await openConfirmDialog({ title: 'Promote memory?', message: `Raise this record to ${actBtn.dataset.tier}?`, confirmLabel: 'Promote' }) || pid !== state.activeProjectId) return;
        await apiFetch(`/api/memory/${encodeURIComponent(actBtn.dataset.factId)}/promote`, {
          method: 'POST', body: JSON.stringify({ target_tier: actBtn.dataset.tier }),
        });
        await refreshSnapshot(false);
      } else if (action === 'run-mission') {
        await apiFetch(`/api/missions/${encodeURIComponent(actBtn.dataset.slug)}/run`, { method: 'POST', body: '{}' });
        await refreshSnapshot(false);
      } else if (action === 'schedule-state') {
        await apiFetch(`/api/schedules/${encodeURIComponent(actBtn.dataset.slug)}/${actBtn.dataset.next}`, { method: 'POST', body: '{}' });
        await refreshSnapshot();
      } else if (action === 'schedule-runs') {
        const runs = await apiFetch(`/api/schedules/${encodeURIComponent(actBtn.dataset.slug)}/runs`);
        const cell = actBtn.closest('td');
        const pre = cell.querySelector('pre') || document.createElement('pre');
        pre.className = 'code-box';
        pre.textContent = runs.length ? JSON.stringify(runs,null,2) : 'No runs yet';
        cell.appendChild(pre);
      } else if (action === 'tick-schedule') {
        await apiFetch(`/api/schedules/${encodeURIComponent(actBtn.dataset.slug)}/tick`, { method: 'POST', body: JSON.stringify({ force: true }) });
        await refreshSnapshot(false);
      } else if (action === 'fork-session') {
        const sid = activeSessionId();
        const forked = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/fork`, {
          method: 'POST', body: JSON.stringify({ at_seq: Number(actBtn.dataset.seq) }),
        });
        state.sessionsByProject[state.activeProjectId] = forked.id;
        await refreshSnapshot(false);
      } else if (action === 'inspect-artifact') {
        const pid = state.activeProjectId;
        const result = await apiFetch(`/api/artifacts/${encodeURIComponent(actBtn.dataset.id)}`);
        if (pid !== state.activeProjectId) return;
        state.selectedArtifact = result;
        renderView();
      } else if (action === 'deploy-artifact') {
        await apiFetch(`/api/artifacts/${encodeURIComponent(actBtn.dataset.id)}/deploy`, {
          method: 'POST', body: JSON.stringify({ target: 'local_sandbox' }),
        });
        await refreshSnapshot(false);
      } else if (action === 'reap-deployments') {
        await apiFetch('/api/deployments/reap', { method: 'POST', body: '{}' });
        await refreshSnapshot(false);
      } else if (action === 'revoke-grant') {
        const sid = activeSessionId();
        if (!sid) return;
        const res = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/grants/revoke`, {
          method: 'POST', body: actBtn.dataset.grant,
        });
        showToast(res.revoked ? 'Taken back. The next matching call asks again.' : 'That choice was already gone.');
        await refreshGrants();
      } else if (action === 'untaint') {
        await untaintActiveChat();
      } else if (action === 'run-eval') {
        const pid = state.activeProjectId;
        const result = await withProgress('Running checks', () => apiFetch('/api/eval'), { done: 'Checks finished.' });
        if (pid !== state.activeProjectId) return;
        state.evalReport = result;
        renderView();
      }
    } catch (err) { showToast(err.message); }
  });

  function readSessionClassFormPayload() {
    const orchProvEl = document.getElementById('sess-prov-orch');
    const orchProv = orchProvEl ? orchProvEl.value.trim().toLowerCase() : '';
    const orch = readProviderModelValue('sess-prov-orch', 'sess-cls-orch', 'sess-cls-orch-custom');
    const worker = readProviderModelValue('sess-prov-coder', 'sess-cls-coder', 'sess-cls-coder-custom', orchProv);
    const ctx = activeComposerContext();
    const primary = orch || worker || ctx.primaryModel;
    if (!primary) return null;
    const effectiveOrch = orch || primary;
    return {
      primary: effectiveOrch,
      classes: {
        orchestrator: effectiveOrch,
        coder: worker || null,
        ...readRoleOverrides('sess'),
        custom: ctx.overrideClasses.custom,
      },
    };
  }

  async function applyComposerModelUpdate(ctx, primary, classes, notifyLabel) {
    if (ctx.mode === 'bot' && ctx.slug) {
      await apiFetch(`/api/bots/${encodeURIComponent(ctx.slug)}/update`, {
        method: 'POST',
        body: JSON.stringify({ model_classes: classes }),
      }, false);
      await refreshBots(false);
      await loadBotDetail(ctx.slug);
    } else if (ctx.sid) {
      await apiFetch(`/api/sessions/${encodeURIComponent(ctx.sid)}/model`, {
        method: 'POST',
        body: JSON.stringify({ model: primary, model_classes: classes }),
      });
      await refreshSnapshot(false);
    }
    if (notifyLabel) showToast(notifyLabel);
  }

  async function applyQuickSessionModel(modelSpec) {
    let trimmed = String(modelSpec || '').trim();
    if (!trimmed || trimmed === CUSTOM_MODEL_SENTINEL) return;
    const provSel = document.getElementById('chat-provider-select');
    const provId = provSel ? provSel.value.trim().toLowerCase() : '';
    if (provId && !parseModelSpecClient(trimmed).provider) {
      trimmed = `${provId}/${trimmed}`;
    }
    let ctx = activeComposerContext();
    if (ctx.mode !== 'bot' && !ctx.sid) {
      const lead = await apiFetch('/api/crewmates/lead', { method: 'POST', body: '{}' });
      state.sessionsByProject[state.activeProjectId] = lead.front_desk_session_id;
      ctx = Object.assign({}, ctx, {
        sid: lead.front_desk_session_id,
        contextKey: sessionKey(state.activeProjectId, lead.front_desk_session_id),
      });
    }
    const classes = { ...ctx.overrideClasses, orchestrator: trimmed };
    state.composerProviderId = parseModelSpecClient(trimmed).provider;
    state.composerProviderSessionKey = ctx.contextKey;
    const toastMsg = ctx.mode === 'bot'
      ? `Model for @${ctx.slug}: ${trimmed}`
      : `Model for this chat: ${trimmed}`;
    await applyComposerModelUpdate(ctx, trimmed, classes, toastMsg);
  }

  mainPanel.addEventListener('change', async (e) => {
    if (e.target.id === 'allow-kind') {
      state.allowDraft.kind = e.target.value === 'command' ? 'command' : 'folder';
      state.allowDraft.error = '';
      renderView();
      document.getElementById('allow-value')?.focus();
      return;
    }
    if (e.target.id === 'allow-write' || e.target.id === 'allow-always') {
      state.allowDraft[e.target.id === 'allow-write' ? 'write' : 'always'] = e.target.checked;
      return;
    }
    if (e.target.id === 'board-filter-bot') {
      state.boardFilterBot = e.target.value;
      renderView();
    } else if (e.target.id === 'board-filter-project') {
      state.boardFilterProject = e.target.value;
      renderView();
    } else if (e.target.id === 'board-filter-epic') {
      state.boardFilterEpic = e.target.value;
      renderView();
    } else if (e.target.id === 'board-max-parallel') {
      const n = Number(e.target.value);
      if (!Number.isInteger(n) || n < 1 || n > 16) return;
      try {
        await apiFetch('/api/board/settings', { method: 'POST', body: JSON.stringify({ max_parallel_workers: n }) }, false);
        await refreshBoard();
      } catch (err) { showToast(err.message, true); }
    } else if (e.target.id === 'xray-session-select') {
      state.sessionsByProject[state.activeProjectId] = e.target.value;
      await loadSessionEvents(e.target.value);
      updateChrome();
      renderView();
    } else if (e.target.id === 'chat-crew-select') {
      state.selectedCrewmateSlug = e.target.value;
    } else if (e.target.id === 'bot-target-project-select') {
      state.botTargetProjectId = e.target.value;
    } else if (e.target.id === 'composer-image-file') {
      const files = Array.from(e.target.files || []);
      e.target.value = '';
      for (const file of files) {
        try { await uploadImageFile(file); } catch (err) { showToast(err.message || String(err), true); }
      }
      return;
    } else if (e.target.id === 'chat-provider-select') {
      const pid = e.target.value.trim().toLowerCase();
      state.composerProviderId = pid;
      state.composerProviderSessionKey = activeComposerContext().contextKey;
      syncComposerProviderAndModel(pid);
      if (pid) {
        await discoverModelsForProvider(pid, true);
      }
    } else if (e.target.id === 'chat-model-select') {
      if (!toggleCustomModelInput(e.target)) {
        try { await applyQuickSessionModel(e.target.value); } catch (err) { showToast(err.message); }
      }
    } else if (e.target.classList && e.target.classList.contains('provider-select')) {
      const modelId = e.target.dataset.modelTarget;
      const modelSel = modelId ? document.getElementById(modelId) : null;
      const customId = modelSel && modelSel.dataset && modelSel.dataset.customTarget;
      const customEl = customId ? document.getElementById(customId) : null;
      const statusEl = modelSel && modelSel.closest('.field') && modelSel.closest('.field').querySelector('.picker-status');
      const inheritFromId = e.target.dataset.inheritFrom;
      const parentProvEl = inheritFromId ? document.getElementById(inheritFromId) : null;
      const parentProvId = parentProvEl ? parentProvEl.value.trim().toLowerCase() : '';
      const pid = e.target.value.trim().toLowerCase();
      const effectiveProv = pid || parentProvId;
      syncProviderModelPair(e.target, modelSel, customEl, statusEl, '', {
        overrideProvider: pid,
        inheritFromProv: parentProvId,
        inheritProviderLabel: inheritFromId ? inheritProviderLabelText(parentProvId) : undefined,
      });
      cascadeProviderInheritChange(mainPanel, e.target);
      if (effectiveProv && (!state.modelsByProvider[effectiveProv] || state.providerErrors[effectiveProv])) {
        discoverModelsForProvider(effectiveProv, true);
      }
    } else if (e.target.classList && e.target.classList.contains('model-select')) {
      toggleCustomModelInput(e.target);
    }
  });

  mainPanel.addEventListener('input', (e) => {
    if (e.target.id === 'xray-slider') {
      state.scrubSeq = Number(e.target.value);
      const events = state.eventsBySession[sessionKey(state.activeProjectId, activeSessionId())] || [];
      const event = events.find(ev => ev.seq === state.scrubSeq);
      document.getElementById('xray-position').textContent = `event ${state.scrubSeq} of ${e.target.max}`;
      document.getElementById('xray-event').textContent = event ? JSON.stringify(event, null, 2) : 'No event at this position';
      const fork = mainPanel.querySelector('[data-action="fork-session"]');
      if (fork) fork.dataset.seq = String(state.scrubSeq);
      return;
    }
    if (e.target.id === 'chat-search-input') {
      state.chatSearchQuery = e.target.value;
      if (state.view === 'bot') renderBotMessages(false);
      else renderChatMessages(false);
      return;
    }
    if (e.target.id === 'msg-edit-textarea' && state.editingTurn) {
      state.editingTurn.draft = e.target.value;
      return;
    }
    if (e.target.id === 'allow-value') {
      state.allowDraft.value = e.target.value;
      return;
    }
    if (e.target.id === 'chat-input' || e.target.id === 'bot-chat-input') {
      e.target.style.height = 'auto';
      e.target.style.height = `${Math.min(e.target.scrollHeight, 160)}px`;
      const ctx = activeComposerContext();
      if (ctx && ctx.contextKey) {
        delete state.historyIdxByContext[ctx.contextKey];
        state.draftsByContext[ctx.contextKey] = e.target.value;
      }
      state.slashIdx = 0;
      renderSlashPopup(e.target);
      state.mentionIdx = 0;
      renderMentionPopup(e.target);
    }
  });

  mainPanel.addEventListener('keydown', async (e) => {
    if (e.target.id === 'chat-input' && e.ctrlKey && e.key === 'u') {
      e.preventDefault();
      e.target.value = '';
      e.target.dispatchEvent(new Event('input', { bubbles: true }));
      return;
    }
    if (e.target.id === 'chat-input' && e.altKey && ['ArrowUp','ArrowDown'].includes(e.key)) return;
    if (e.target.id === 'chat-model-custom' && e.key === 'Enter') {
      e.preventDefault();
      try {
        await applyQuickSessionModel(e.target.value);
        e.target.classList.add('hidden');
      } catch (err) { showToast(err.message); }
      return;
    }
    if (e.target.id === 'msg-edit-textarea') {
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        const form = e.target.closest('.msg-edit-box');
        if (form) form.requestSubmit();
      } else if (e.key === 'Escape') {
        e.preventDefault();
        state.editingTurn = null;
        if (state.view === 'bot') renderBotMessages(false);
        else renderChatMessages(false);
      }
      return;
    }
    if (e.target.id === 'chat-input' || e.target.id === 'bot-chat-input') {
      const inp = e.target;
      const formId = inp.id === 'bot-chat-input' ? 'bot-chat-form' : 'chat-form';
      const popup = document.getElementById('slash-popup');
      const popupOpen = Boolean(popup && !popup.classList.contains('hidden') && state.slashMatches.length > 0);

      if (popupOpen) {
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          state.slashIdx = (state.slashIdx + 1) % state.slashMatches.length;
          renderSlashPopup(inp);
          return;
        }
        if (e.key === 'ArrowUp') {
          e.preventDefault();
          state.slashIdx = (state.slashIdx - 1 + state.slashMatches.length) % state.slashMatches.length;
          renderSlashPopup(inp);
          return;
        }
        if (e.key === 'Tab') {
          e.preventDefault();
          const chosen = state.slashMatches[state.slashIdx] || state.slashMatches[0];
          if (chosen) {
            inp.value = chosen.cmd === '/new' ? '/new ' : chosen.cmd;
            popup.classList.add('hidden');
            state.slashMatches = [];
            inp.setSelectionRange(inp.value.length, inp.value.length);
          }
          return;
        }
        if (e.key === 'Escape') {
          e.preventDefault();
          popup.classList.add('hidden');
          state.slashMatches = [];
          return;
        }
        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          const chosen = state.slashMatches[state.slashIdx] || state.slashMatches[0];
          if (chosen) inp.value = chosen.cmd;
          popup.classList.add('hidden');
          state.slashMatches = [];
          const form = document.getElementById(formId);
          if (form) form.requestSubmit();
          return;
        }
      }

      const mentionPopup = document.getElementById('mention-popup');
      const mentionOpen = Boolean(mentionPopup && !mentionPopup.classList.contains('hidden') && state.mentionMatches.length > 0);
      if (mentionOpen) {
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          state.mentionIdx = (state.mentionIdx + 1) % state.mentionMatches.length;
          renderMentionPopup(inp);
          return;
        }
        if (e.key === 'ArrowUp') {
          e.preventDefault();
          state.mentionIdx = (state.mentionIdx - 1 + state.mentionMatches.length) % state.mentionMatches.length;
          renderMentionPopup(inp);
          return;
        }
        if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) {
          e.preventDefault();
          const chosen = state.mentionMatches[state.mentionIdx] || state.mentionMatches[0];
          if (chosen) applyMentionSelection(inp, chosen.token);
          return;
        }
        if (e.key === 'Escape') {
          e.preventDefault();
          hideMentionPopup();
          return;
        }
      }

      if (e.key === 'ArrowUp' && !e.shiftKey && ((inp.selectionStart === 0 && inp.selectionEnd === 0)
          || state.historyIdxByContext[activeComposerContext().contextKey] !== undefined)) {
        const ctxKey = activeComposerContext().contextKey;
        const hist = state.promptHistoryByContext[ctxKey] || [];
        if (hist.length > 0) {
          e.preventDefault();
          let idx = state.historyIdxByContext[ctxKey];
          if (idx === undefined) {
            state.draftsByContext[ctxKey] = inp.value;
            idx = hist.length - 1;
          } else {
            idx = Math.max(0, idx - 1);
          }
          state.historyIdxByContext[ctxKey] = idx;
          inp.value = hist[idx];
          inp.style.height = 'auto';
          inp.style.height = `${Math.min(inp.scrollHeight, 160)}px`;
          inp.setSelectionRange(inp.value.length, inp.value.length);
        }
        return;
      }
      if (e.key === 'ArrowDown' && !e.shiftKey && inp.selectionStart === inp.value.length) {
        const ctxKey = activeComposerContext().contextKey;
        const hist = state.promptHistoryByContext[ctxKey] || [];
        let idx = state.historyIdxByContext[ctxKey];
        if (idx !== undefined && hist.length > 0) {
          e.preventDefault();
          if (idx + 1 < hist.length) {
            idx += 1;
            state.historyIdxByContext[ctxKey] = idx;
            inp.value = hist[idx];
          } else {
            delete state.historyIdxByContext[ctxKey];
            inp.value = state.draftsByContext[ctxKey] || '';
          }
          inp.style.height = 'auto';
          inp.style.height = `${Math.min(inp.scrollHeight, 160)}px`;
          inp.setSelectionRange(inp.value.length, inp.value.length);
        }
        return;
      }

      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        const form = document.getElementById(formId);
        if (form) form.requestSubmit();
      }
    }
  });

  mainPanel.addEventListener('submit', async (e) => {
    if (e.target.id === 'mailbox-send-form') {
      e.preventDefault();
      const from_bot = e.target.dataset.fromBot || 'operator';
      const to_bot = document.getElementById('mb-to-bot').value;
      const kind = document.getElementById('mb-kind').value;
      const subject = document.getElementById('mb-subject').value.trim();
      const body = document.getElementById('mb-body').value.trim();
      if (!subject || !body) return;
      try {
        await apiFetch('/api/bots/messages', {
          method: 'POST',
          body: JSON.stringify({ from_bot, to_bot, kind, subject, body, wake: true }),
        }, false);
        document.getElementById('mb-subject').value = '';
        document.getElementById('mb-body').value = '';
        await refreshBoard();
        if (state.view === 'bot' && state.activeBotSlug) await loadBotDetail(state.activeBotSlug);
        showToast(`Message sent to @${to_bot}`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'session-search') {
      e.preventDefault();
      const query = e.target.elements.namedItem('query').value.trim();
      const output = document.getElementById('session-hits');
      const request = String(Number(output.dataset.request || 0) + 1);
      output.dataset.request = request;
      output.textContent = 'Searching…';
      try {
        const {hits} = await apiFetch(`/api/sessions?q=${encodeURIComponent(query)}`);
        if (!output.isConnected || output.dataset.request !== request) return;
        output.innerHTML = hits.map(hit =>
          `<button type="button" class="cmd-item" data-hit="${esc(hit.session_id)}" data-seq="${esc(hit.seq)}">
           <strong>${esc(hit.title)} · #${esc(hit.seq)}</strong><span class="muted">${esc(hit.snippet)}</span></button>`
        ).join('') || 'No matching events';
      } catch (err) { if (output.dataset.request === request) output.textContent = err.message; }
      return;
    }
    if (e.target.id === 'allow-form') {
      e.preventDefault();
      await submitAllowForm(e.target);
      return;
    }
    if (e.target.id === 'knowledge-add-form') {
      e.preventDefault();
      const key = (document.getElementById('know-key') || {}).value || '';
      const tier = (document.getElementById('know-tier') || {}).value || 'verified';
      const scope = ((document.getElementById('know-scope') || {}).value || '').trim() || undefined;
      const content = (document.getElementById('know-content') || {}).value || '';
      if (!key.trim() || !content.trim()) return;
      try {
        await apiFetch('/api/knowledge', {
          method: 'POST',
          body: JSON.stringify({ key: key.trim(), tier, project_scope: scope, content: content.trim() }),
        }, false);
        document.getElementById('know-key').value = '';
        document.getElementById('know-content').value = '';
        await refreshKnowledge();
        showToast(`Saved shared knowledge: ${key.trim()}`);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'bot-todo-form' && state.activeBotSlug) {
      e.preventDefault();
      const titleEl = document.getElementById('todo-new-title');
      const title = titleEl ? titleEl.value.trim() : '';
      if (!title) return;
      const priority = (document.getElementById('todo-new-priority') || {}).value || 'normal';
      const recurrence = (document.getElementById('todo-new-recurrence') || {}).value || 'none';
      const due_at = ((document.getElementById('todo-new-due') || {}).value || '').trim() || undefined;
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/todos`, {
          method: 'POST',
          body: JSON.stringify({ title, priority, recurrence, due_at }),
        }, false);
        titleEl.value = '';
        await loadBotDetail(state.activeBotSlug);
        await refreshBots();
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.classList && e.target.classList.contains('msg-edit-box')) {
      e.preventDefault();
      const seq = Number(e.target.dataset.editSubmitSeq);
      const ta = e.target.querySelector('#msg-edit-textarea');
      const restoreBox = e.target.querySelector('#msg-edit-restore-code');
      const restoreCode = restoreBox ? Boolean(restoreBox.checked) : false;
      const mode = state.view === 'bot' ? 'bot' : 'chat';
      await submitEditedTurn(mode, seq, ta ? ta.value : '', restoreCode);
      return;
    }
    if (e.target.id === 'bot-chat-form' && state.activeBotSlug) {
      e.preventDefault();
      const inp = document.getElementById('bot-chat-input');
      let val = inp ? inp.value.trim() : '';
      if (!val) return;
      inp.value = '';
      inp.style.height = 'auto';
      const popup = document.getElementById('slash-popup');
      if (popup) popup.classList.add('hidden');
      state.slashMatches = [];
      hideMentionPopup();
      const slug = state.activeBotSlug;
      const ctxKey = `bot:${slug}`;
      delete state.draftsByContext[ctxKey];
      if (val.startsWith('/') && !val.includes(' ') && !val.includes('\n')) {
        val = resolveAutoSlashCommand(val, BOT_SLASH_CMDS);
      }
      if (val === '/new' || val === '/clear') {
        try {
          await apiFetch(`/api/bots/${encodeURIComponent(slug)}/reset`, { method: 'POST', body: '{}' }, false);
          await loadBotDetail(slug);
          showToast(`Started a new front desk chat for @${slug}`);
        } catch (err) { showToast(err.message, true); }
        return;
      }
      if (val === '/stop') { await stopActiveGeneration(); return; }
      if (val === '/export') { exportActiveConversationMarkdown(); return; }
      if (val === '/theme') {
        cycleTheme();
        showToast(`Theme: ${state.theme}`);
        return;
      }
      if (val === '/focus') {
        applyFocusMode(!state.focusMode);
        showToast(`Focus mode ${state.focusMode ? 'on' : 'off'}`);
        return;
      }
      if (val === '/help') { openHelpModal(); return; }
      if (val === '/settings') { openSettingsModal(); return; }
      if (val === '/project') { openProjectModal('open'); return; }
      if (val === '/board') {
        state.activeBotSlug = null;
        state.view = 'board';
        updateChrome();
        renderView();
        refreshBoard();
        return;
      }
      if (val === '/attention') {
        state.activeBotSlug = null;
        state.view = 'attention';
        updateChrome();
        renderView();
        refreshAttention();
        return;
      }
      if (val === '/xray') return openInspector('workspace', { showContext: true });
      if (inspectorKeyForCommand(val)) return openInspector(inspectorKeyForCommand(val));
      if (val === '/canvases') {
        state.botSubTab = 'canvases';
        renderView();
        refreshCanvases();
        return;
      }
      if (val === '/schedules') {
        state.botSubTab = 'schedules';
        renderView();
        refreshBotSchedules();
        return;
      }
      if (val === '/tasks') {
        state.botSubTab = 'tasks';
        renderView();
        return;
      }
      if (val === '/playbook') {
        state.playbookOpen = !state.playbookOpen;
        renderView();
        return;
      }
      if (val === '/ask' || val === '/plan' || val === '/auto') {
        try {
          await apiFetch('/api/policy/mode', { method: 'POST', body: JSON.stringify({ mode: val.slice(1), all_projects: true }) });
          await refreshSnapshot(false);
          showToast(`Policy mode: ${val.slice(1)}`);
        } catch (err) { showToast(err.message, true); }
        return;
      }
      if (val === '/cleanup') {
        try {
          const res = await apiFetch(`/api/bots/${encodeURIComponent(slug)}/cleanup`, { method: 'POST', body: '{}' }, false);
          await loadBotDetail(slug);
          await refreshBots();
          showToast(`Archived ${res.archived_count || 0} finished worker chat(s)`);
        } catch (err) { showToast(err.message, true); }
        return;
      }
      if (val === '/wake') {
        try {
          await apiFetch(`/api/bots/${encodeURIComponent(slug)}/wake`, { method: 'POST', body: '{}' }, false);
          await loadBotDetail(slug);
        } catch (err) { showToast(err.message, true); }
        return;
      }
      recordPromptHistory(ctxKey, val);
      const target = state.botTargetProjectId;
      const original = val;
      val = await expandContextMentions(original);
      const detail = state.botDetailsBySlug[slug];
      const bot = (detail && detail.bot) || (state.bots || []).find((b) => b.slug === slug);
      let slot = null;
      if (bot && bot.front_desk_session_id) {
        slot = ensureStreamSlot('__bots__', bot.front_desk_session_id);
        slot.running = true;
        slot.stopping = false;
        slot.startedAt = Date.now();
        slot.activeTool = '';
        slot.prompt = val;
        slot.thinking = '';
        slot.text = '';
        slot.tools = []; slot.workers = [];
        renderBotMessages(true);
        syncComposerRunningState();
      }
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(slug)}/prompt`, {
          method: 'POST',
          body: JSON.stringify({
            prompt: val,
            target_project: target || undefined,
          }),
        }, false);
      } catch (err) {
        if (slot) {
          slot.running = false;
          slot.stopping = false;
        }
        state.draftsByContext[ctxKey] = original;
        showToast(err.message, true);
        await loadBotDetail(slug);
        syncComposerRunningState();
      }
      return;
    }
    if (e.target.id === 'session-model-form') {
      e.preventDefault();
      const ctx = activeComposerContext();
      if (ctx.mode !== 'bot' && !ctx.sid) return;
      const resolved = readSessionClassFormPayload();
      if (!resolved) {
        showToast('Select a provider and model for at least one class', true);
        return;
      }
      try {
        state.sessionModelEditorOpen = false;
        const msg = ctx.mode === 'bot'
          ? `@${ctx.slug} model updated: ${resolved.primary}`
          : `Model for this chat: ${resolved.primary}`;
        await applyComposerModelUpdate(ctx, resolved.primary, resolved.classes, msg);
      } catch (err) { showToast(err.message, true); }
      return;
    }
    if (e.target.id === 'chat-form') {
      e.preventDefault();
      const inp = document.getElementById('chat-input');
      let val = inp ? inp.value : '';
      const imgs = state.pendingImages.map((img) => ({
        blob_hash: img.blob_hash,
        mime_type: img.mime_type,
        alt: img.alt || '',
      }));
      if (!val.trim() && imgs.length === 0) return;
      // A message that leads with `#` is kept as a draft, never sent. `\#` sends a real `#`.
      if (imgs.length === 0) {
        const kept = keepAsNoteDraft(val);
        if (kept === 'empty') return;
        if (kept) {
          if (inp) { inp.value = ''; inp.style.height = 'auto'; inp.dispatchEvent(new Event('input', { bubbles: true })); }
          const ck = activeComposerContext().contextKey;
          if (ck) delete state.draftsByContext[ck];
          return;
        }
      }
      if (val.trim().startsWith('\\#')) val = val.trim().slice(1);
      if (inp) {
        inp.value = '';
        inp.style.height = 'auto';
      }
      state.pendingImages = [];
      const ctxKey = activeComposerContext().contextKey;
      if (ctxKey) delete state.draftsByContext[ctxKey];
      const popup = document.getElementById('slash-popup');
      if (popup) popup.classList.add('hidden');
      state.slashMatches = [];
      hideMentionPopup();
      try { await handleSlashOrPrompt(val, imgs); } catch (err) { showToast(err.message, true); }
    }
  });

  mainPanel.addEventListener('paste', async (e) => {
    if (e.target.id !== 'chat-input') return;
    const items = Array.from((e.clipboardData && e.clipboardData.items) || []);
    const imageFiles = items
      .filter((it) => it.kind === 'file' && it.type && it.type.startsWith('image/'))
      .map((it) => it.getAsFile())
      .filter(Boolean);
    if (imageFiles.length === 0) return;
    e.preventDefault();
    for (const file of imageFiles) {
      try { await uploadImageFile(file); } catch (err) { showToast(err.message || String(err), true); }
    }
  });

  mainPanel.addEventListener('dragover', (e) => {
    const wrap = e.target.closest('.composer-wrap');
    if (!wrap || state.view !== 'chat') return;
    if (e.dataTransfer && Array.from(e.dataTransfer.types || []).includes('Files')) {
      e.preventDefault();
      wrap.classList.add('is-dragover');
    }
  });

  mainPanel.addEventListener('dragleave', (e) => {
    const wrap = e.target.closest('.composer-wrap');
    if (wrap) wrap.classList.remove('is-dragover');
  });

  mainPanel.addEventListener('drop', async (e) => {
    const wrap = e.target.closest('.composer-wrap');
    if (!wrap || state.view !== 'chat') return;
    wrap.classList.remove('is-dragover');
    const files = Array.from((e.dataTransfer && e.dataTransfer.files) || [])
      .filter((f) => f.type && f.type.startsWith('image/'));
    if (files.length === 0) return;
    e.preventDefault();
    for (const file of files) {
      try { await uploadImageFile(file); } catch (err) { showToast(err.message || String(err), true); }
    }
  });

  document.getElementById('toggle-console-btn').addEventListener('click', () => {
    setConsoleOpen(!state.consoleOpen);
  });
  document.getElementById('console-close-btn').addEventListener('click', () => {
    setConsoleOpen(false);
  });
  document.getElementById('console-clear-btn').addEventListener('click', () => {
    state.consoleLogs = [];
    state.consoleUnreadErrors = 0;
    try { sessionStorage.removeItem(CONSOLE_STORAGE_KEY); } catch (_) {}
    renderDevConsole();
  });
  document.getElementById('console-filter-group').addEventListener('click', (e) => {
    const btn = e.target.closest('[data-cfilter]');
    if (!btn) return;
    state.consoleFilter = btn.dataset.cfilter;
    renderDevConsole();
  });
  document.getElementById('console-copy-all-btn').addEventListener('click', async () => {
    const text = getFilteredConsoleLogs().map(formatConsoleEntryText).join('\n');
    if (!text) {
      showToast('No console entries to copy');
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
      showToast(`Copied ${getFilteredConsoleLogs().length} console entries`);
    } catch (err) {
      showToast('Clipboard copy failed: ' + (err.message || err), true);
    }
  });
  document.getElementById('dev-console-body').addEventListener('click', async (e) => {
    const copyBtn = e.target.closest('[data-copy-log]');
    if (!copyBtn) return;
    const id = Number(copyBtn.dataset.copyLog);
    const entry = state.consoleLogs.find((x) => x.id === id);
    if (!entry) return;
    try {
      await navigator.clipboard.writeText(formatConsoleEntryText(entry));
      showToast('Copied console entry');
    } catch (err) {
      showToast('Clipboard copy failed: ' + (err.message || err), true);
    }
  });
  document.getElementById('main-panel').addEventListener('change', async (e) => {
    const todoChk = e.target.closest('[data-todo-toggle]');
    if (todoChk && state.activeBotSlug) {
      try {
        await apiFetch(`/api/bots/${encodeURIComponent(state.activeBotSlug)}/todos/${encodeURIComponent(todoChk.dataset.todoToggle)}/update`, {
          method: 'POST',
          body: JSON.stringify({ done: todoChk.checked }),
        }, false);
        await loadBotDetail(state.activeBotSlug);
        await refreshBots();
      } catch (err) { showToast(err.message, true); }
    }
  });

  window.addEventListener('message', async (ev) => {
    const frame = state.canvasIframe;
    if (!frame || ev.source !== frame.contentWindow) return;
    const msg = ev.data;
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'epicradle:ready') {
      const cv = state.activeCanvasDetail;
      if (!cv) return;
      state.canvasChannelId = 'ch-' + Date.now() + '-' + Math.random().toString(36).slice(2, 8);
      frame.contentWindow.postMessage({
        type: 'epicradle:render',
        channelId: state.canvasChannelId,
        html: cv.html || '',
        data: cv.data || {},
        state: buildCanvasLiveState(),
      }, '*');
      return;
    }
    if (msg.type === 'epicradle:canvas_error') {
      if (state.canvasChannelId && msg.channelId !== state.canvasChannelId) return;
      const errText = String(msg.message || 'Unknown canvas script error');
      state.canvasError = errText;
      logConsole('error', 'canvas', errText);
      const errSlot = frame.parentElement && frame.parentElement.querySelector('.canvas-error-bar');
      if (!errSlot && frame.parentElement) {
        const bar = document.createElement('div');
        bar.className = 'canvas-error-bar';
        bar.innerHTML = `<span>Canvas runtime error: ${esc(errText)}</span><button type="button" class="btn btn-xs" id="canvas-dismiss-err">✕</button>`;
        frame.parentElement.insertBefore(bar, frame);
      }
      return;
    }
    if (msg.type === 'epicradle:action') {
      if (!state.canvasChannelId || msg.channelId !== state.canvasChannelId) return;
      const reply = (ok, resultOrErr) => {
        if (!frame.contentWindow) return;
        frame.contentWindow.postMessage({
          type: 'epicradle:action_result',
          requestId: msg.requestId,
          ok,
          result: ok ? resultOrErr : undefined,
          error: ok ? undefined : String(resultOrErr),
        }, '*');
      };
      const action = String(msg.action || '');
      const p = (msg.payload && typeof msg.payload === 'object') ? msg.payload : {};
      const MUTATING_CANVAS_ACTIONS = new Set([
        'wake_bot',
        'board_run_ready',
        'board_approve',
        'board_rework',
        'schedule_tick',
        'todo_toggle',
      ]);
      try {
        if (MUTATING_CANVAS_ACTIONS.has(action)) {
          if (msg.userActivated !== true) {
            throw new Error('Mutating canvas actions must be triggered by a direct user click');
          }
          const nowMs = Date.now();
          if (nowMs - (state.canvasLastActionAt || 0) < 800) {
            throw new Error('Canvas action rate-limited; please wait a moment');
          }
          state.canvasLastActionAt = nowMs;
          // The canvas iframe runs model-written script, so its userActivated flag can be
          // forged. Every mutating action needs a confirmation the parent page renders itself.
          const allowed = await openConfirmDialog({
            title: 'Living Canvas action',
            message: `This canvas wants to ${describeCanvasAction(action, p)}. Canvas scripts are written by the model, so allow this only if you just asked for it.`,
            confirmLabel: 'Allow',
          });
          if (!allowed) {
            throw new Error('Canvas action declined by the user');
          }
        }
        let result = null;
        if (action === 'wake_bot') {
          const targetBot = String(p.bot || state.activeBotSlug || 'lead').trim();
          result = await apiFetch(`/api/bots/${encodeURIComponent(targetBot)}/wake`, {
            method: 'POST',
            body: JSON.stringify({ message: p.prompt ? String(p.prompt) : undefined }),
          }, false);
          showToast(`Canvas action: woke @${targetBot}`);
        } else if (action === 'board_run_ready') {
          result = await apiFetch('/api/board/run', {
            method: 'POST',
            body: JSON.stringify({ task_id: p.task_id || undefined, epic_id: p.epic_id || undefined }),
          }, false);
          await refreshBoard();
          showToast('Canvas action: dispatched Ready tasks');
        } else if (action === 'board_approve') {
          if (!p.task_id) throw new Error('board_approve requires task_id');
          result = await apiFetch(`/api/board/tasks/${encodeURIComponent(p.task_id)}/update`, {
            method: 'POST',
            body: JSON.stringify({ column: 'done' }),
          }, false);
          await refreshBoard();
          showToast(`Canvas action: approved ${p.task_id}`);
        } else if (action === 'board_rework') {
          if (!p.task_id) throw new Error('board_rework requires task_id');
          result = await apiFetch(`/api/board/tasks/${encodeURIComponent(p.task_id)}/update`, {
            method: 'POST',
            body: JSON.stringify({ rework_feedback: String(p.feedback || 'Requested rework from Living Canvas') }),
          }, false);
          await refreshBoard();
          showToast(`Canvas action: requested rework for ${p.task_id}`);
        } else if (action === 'schedule_tick') {
          if (!p.schedule_id) throw new Error('schedule_tick requires schedule_id');
          result = await apiFetch(`/api/bot-schedules/${encodeURIComponent(p.schedule_id)}/tick`, {
            method: 'POST',
            body: JSON.stringify({ force: Boolean(p.force ?? true) }),
          }, false);
          await refreshBotSchedules();
          showToast('Canvas action: ticked schedule');
        } else if (action === 'todo_toggle') {
          if (!p.todo_id) throw new Error('todo_toggle requires todo_id');
          const bSlug = String(p.bot || state.activeBotSlug || 'lead').trim();
          result = await apiFetch(`/api/bots/${encodeURIComponent(bSlug)}/todos/${encodeURIComponent(p.todo_id)}/update`, {
            method: 'POST',
            body: JSON.stringify({ done: Boolean(p.done) }),
          }, false);
          if (state.view === 'bot' && state.activeBotSlug === bSlug) await loadBotDetail(bSlug);
          showToast(`Canvas action: updated todo on @${bSlug}`);
        } else if (action === 'navigate') {
          if (p.bot) await selectBot(String(p.bot));
          else if (p.view === 'board') { state.activeBotSlug = null; state.view = 'board'; updateChrome(); renderView(); refreshBoard(); }
          else if (p.view === 'canvases') { state.activeBotSlug = null; state.view = 'canvases'; updateChrome(); renderView(); refreshCanvases(); }
          result = { navigated: true };
        } else {
          throw new Error(`Disallowed canvas action "${action}"`);
        }
        reply(true, result);
      } catch (err) {
        reply(false, err.message || 'Action rejected');
      }
    }
  });

  function describeCanvasAction(action, p) {
    switch (action) {
      case 'wake_bot': return `wake @${String(p.bot || state.activeBotSlug || 'lead')}`;
      case 'board_run_ready': return p.task_id ? `run board task ${String(p.task_id)}` : 'run every Ready board task';
      case 'board_approve': return `approve board task ${String(p.task_id || '')} and move it to Done`;
      case 'board_rework': return `send board task ${String(p.task_id || '')} back for rework`;
      case 'schedule_tick': return `run schedule ${String(p.schedule_id || '')} now`;
      case 'todo_toggle': return `mark todo ${String(p.todo_id || '')} as ${p.done ? 'done' : 'not done'}`;
      default: return `run "${action}"`;
    }
  }

  async function loadWorkerInspector(taskId) {
    if (!taskId) return;
    try {
      const [evRes, patchRes] = await Promise.all([
        apiFetch(`/api/board/tasks/${encodeURIComponent(taskId)}/worker-events`, {}, false),
        apiFetch(`/api/board/tasks/${encodeURIComponent(taskId)}/patch`, {}, false),
      ]);
      state.workerInspectData = evRes;
      state.workerInspectPatch = patchRes.patch || '';
      renderWorkerInspectorModal();
    } catch (err) { showToast(err.message, true); }
  }

  function openWorkerInspector(taskId) {
    state.workerInspectTaskId = taskId;
    document.getElementById('worker-inspector-modal').classList.remove('hidden');
    loadWorkerInspector(taskId);
  }

  function renderWorkerInspectorModal() {
    const data = state.workerInspectData;
    if (!data || !data.task) return;
    const t = data.task;
    document.getElementById('wi-title').textContent = `Worker · ${t.title}`;
    const badge = document.getElementById('wi-status-badge');
    badge.textContent = data.running ? 'WORKING' : String(t.column || 'unknown').toUpperCase();
    document.getElementById('wi-meta').textContent = `@${t.owner_bot} · ${t.project_name || 'cross-project'} · ${t.agent_class} · session ${(t.worker_session_id || '—').slice(0, 12)}`;
    const diffWrap = document.getElementById('wi-diff-wrap');
    if (state.workerInspectPatch) {
      diffWrap.classList.remove('hidden');
      diffWrap.innerHTML = `<div class="section-head" style="margin-bottom:4px;"><span>WORKTREE DIFF (${t.patch_applied ? 'APPLIED' : 'STAGED'})</span></div>${renderDiffLinesHtml(state.workerInspectPatch)}`;
    } else {
      diffWrap.classList.add('hidden');
      diffWrap.innerHTML = '';
    }
    const feed = document.getElementById('wi-events-feed');
    const evs = (data.events || []).slice(-45);
    feed.innerHTML = evs.length === 0
      ? '<div class="muted">No persisted worker events yet.</div>'
      : evs.map((ev) => {
          const k = ev.kind || {};
          let detail = JSON.stringify(k);
          if (k.type === 'tool_call_started') detail = `→ ${k.tool_name}`;
          else if (k.type === 'tool_call_completed') detail = `✓ ${k.tool_name} (${k.duration_ms || 0}ms)`;
          else if (k.type === 'assistant_delta' || k.type === 'assistant_message') detail = k.text || k.delta || '';
          else if (k.type === 'turn_started') detail = k.refused ? `Turn refused: ${k.refused.reason}` : `Turn started`;
          else if (k.type === 'turn_completed') detail = `Turn finished: ${finishReasonLabel(k.finish_reason)}`;
          return `<div class="wi-event-row"><span class="tag mono">#${esc(ev.seq)} ${esc(k.type || '')}</span> ${esc(String(detail).slice(0, 260))}</div>`;
        }).join('');
    feed.scrollTop = feed.scrollHeight;
  }

  document.getElementById('close-worker-inspector').addEventListener('click', () => {
    state.workerInspectTaskId = null;
    document.getElementById('worker-inspector-modal').classList.add('hidden');
  });
  document.getElementById('wi-refresh-btn').addEventListener('click', () => {
    if (state.workerInspectTaskId) loadWorkerInspector(state.workerInspectTaskId);
  });
  document.getElementById('wi-open-chat-btn').addEventListener('click', async () => {
    const data = state.workerInspectData;
    if (!data || !data.task || !data.task.worker_session_id) return;
    const t = data.task;
    document.getElementById('worker-inspector-modal').classList.add('hidden');
    state.workerInspectTaskId = null;
    state.activeBotSlug = null;
    state.view = 'chat';
    if (t.project_id) {
      setProject(t.project_id);
      state.sessionsByProject[t.project_id] = t.worker_session_id;
    }
    await refreshSnapshot(false, t.project_id || state.activeProjectId);
    await loadSessionEvents(t.worker_session_id, t.project_id || state.activeProjectId);
    updateChrome();
    renderView();
  });
  document.getElementById('wi-steer-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const tid = state.workerInspectTaskId;
    const inp = document.getElementById('wi-steer-input');
    const msg = inp ? inp.value.trim() : '';
    if (!tid || !msg) return;
    try {
      await apiFetch(`/api/board/tasks/${encodeURIComponent(tid)}/steer`, {
        method: 'POST',
        body: JSON.stringify({ message: msg }),
      }, false);
      inp.value = '';
      showToast('Sent mid-flight steering guidance to worker');
      await loadWorkerInspector(tid);
      await refreshBoard();
    } catch (err) { showToast(err.message, true); }
  });

  function buildCommandPaletteItems(query) {
    const q = String(query || '').trim().toLowerCase();
    const items = [
      { label: '★ Open attention queue', meta: 'Approvals, diffs and failures', run: () => { state.activeBotSlug = null; state.view = 'attention'; updateChrome(); renderView(); refreshAttention(); } },
      { label: '▦ Open the board', meta: 'Tasks across all projects', run: () => { state.activeBotSlug = null; state.view = 'board'; updateChrome(); renderView(); refreshBoard(); } },
      { label: '◰ Open canvases', meta: 'Live dashboards bots build', run: () => { state.activeBotSlug = null; state.view = 'canvases'; updateChrome(); renderView(); refreshCanvases(); } },
      { label: '⌘ Open the inspector', meta: 'Overview, inbox, policy, history and MCP', run: () => openInspector('workspace') },
      { label: 'Open or create a project', meta: 'Workspace', run: () => openProjectModal() },
      { label: 'Create bot', meta: 'Cross-project', run: () => openBotModal() },
      { label: '⚙ Choose models and providers', meta: 'Settings', run: () => openSettingsModal() },
      { label: '⛶ Toggle focus mode', meta: 'Cmd+. / Ctrl+.', run: () => { applyFocusMode(!state.focusMode); showToast(`Focus mode ${state.focusMode ? 'on' : 'off'}`); } },
      { label: '◐ Cycle dark, light and high contrast', meta: `Current: ${state.theme}`, run: () => { cycleTheme(); showToast(`Theme: ${state.theme}`); } },
      { label: '? Keyboard shortcuts and commands', meta: 'Help', run: () => openHelpModal() },
      { label: '+ Create board task', meta: 'Give a bot a task', run: () => openBoardTaskModal(state.activeBotSlug || '') },
      { label: '+ Create canvas', meta: 'Blank or live HTML canvas', run: () => openCanvasModal(state.activeBotSlug || 'lead') },
      { label: '+ Create schedule', meta: 'Cron, interval, task event or webhook', run: () => openScheduleModal(state.activeBotSlug || 'lead') },
    ];
    for (const [key, title] of Object.entries(inspectorTabs)) {
      items.push({ label: title, meta: 'Inspector · ' + inspectorCommandNames[key], run: () => openInspector(key) });
    }
    const projectActions = ['/resume', '/copy-tool', '/rewind', '/new', '/swarm', '/clear', '/copy', '/prompts', '/checkpoints', '/checkpoint', '/meter', '/telemetry', '/reflect', '/mermaid', '/briefing', '/eval', '/fork-approaches', '/model', '/events'];
    for (const {cmd, desc} of SLASH_CMDS.filter(c => projectActions.includes(c.cmd))) {
      items.push({ label: cmd, meta: desc + ' · ' + (activeSnapshot()?.project.name || 'project'),
        run: () => handleSlashOrPrompt(cmd).catch(err => showToast(err.message, true)) });
    }
    for (const session of activeSnapshot()?.sessions || []) {
      items.push({ label: session.title || session.id, meta: 'Chat', run: () => selectSession(session.id) });
    }
    for (const b of (state.bots || [])) {
      items.push({ label: `🤖 @${b.slug} · ${b.display_name}`, meta: b.role, run: () => selectBot(b.slug) });
    }
    for (const c of (state.canvases || [])) {
      items.push({
        label: `◰ Canvas: ${c.title}`,
        meta: `@${c.owner_bot} · v${c.version}`,
        run: async () => { state.activeBotSlug = null; state.view = 'canvases'; state.activeCanvasSlug = c.slug; updateChrome(); renderView(); await loadCanvasDetail(c.slug); },
      });
    }
    for (const t of ((state.boardData && state.boardData.tasks) || [])) {
      items.push({
        label: `▦ Task: ${t.title}`,
        meta: `${t.column} · @${t.owner_bot}`,
        run: () => {
          if (t.worker_session_id) openWorkerInspector(t.id);
          else { state.activeBotSlug = null; state.view = 'board'; updateChrome(); renderView(); }
        },
      });
    }
    for (const p of (state.projects || [])) {
      items.push({ label: `📁 Project: ${p.name}`, meta: p.path, run: () => selectProject(p.id) });
    }
    for (const [name, description] of state.catalog) {
      items.push({ label: name, meta: 'Terminal help · ' + description, run: () => {
        const modal = document.getElementById('help-modal');
        const ref = document.getElementById('cli-reference');
        ref.textContent = `${description}\nRun in a terminal for usage and flags\n${name} --help`;
        openHelpModal();
        modal.querySelector('.modal-card').scrollTop = 0;
      } });
    }
    return q ? items.filter((it) => it.label.toLowerCase().includes(q) || String(it.meta || '').toLowerCase().includes(q)) : items;
  }

  let cmdCurrentItems = [];
  function renderCommandPalette() {
    const inp = document.getElementById('cmd-palette-input');
    const host = document.getElementById('cmd-palette-results');
    if (!inp || !host) return;
    cmdCurrentItems = buildCommandPaletteItems(inp.value);
    if (state.cmdPaletteIdx >= cmdCurrentItems.length) state.cmdPaletteIdx = 0;
    host.innerHTML = cmdCurrentItems.length === 0
      ? '<div class="muted" style="padding:12px;">No matching bots, canvases, tasks, or actions.</div>'
      : cmdCurrentItems.map((it, i) => `<button type="button" class="cmd-item${i === state.cmdPaletteIdx ? ' active' : ''}" id="cmd-${i}" data-cmd-idx="${i}">
          <span>${esc(it.label)}</span>
          <span class="muted mono" style="font-size:11px;">${esc(it.meta || '')}</span>
        </button>`).join('');
    markPaletteSelection();
  }

  function markPaletteSelection() {
    const host = document.getElementById('cmd-palette-results');
    const inp = document.getElementById('cmd-palette-input');
    host.querySelector('.active')?.classList.remove('active');
    const current = host.children[state.cmdPaletteIdx];
    if (cmdCurrentItems.length) current?.classList.add('active');
    if (cmdCurrentItems.length && current) {
      inp.setAttribute('aria-activedescendant', current.id);
      current.scrollIntoView?.({block:'nearest'});
    } else inp.removeAttribute('aria-activedescendant');
  }

  function openCommandPalette() {
    state.cmdPaletteOpen = true;
    state.cmdPaletteIdx = 0;
    const modal = document.getElementById('cmd-palette-modal');
    const inp = document.getElementById('cmd-palette-input');
    modal.classList.remove('hidden');
    inp.value = '';
    renderCommandPalette();
    setTimeout(() => inp.focus(), 10);
  }

  function closeCommandPalette() {
    state.cmdPaletteOpen = false;
    document.getElementById('cmd-palette-modal').classList.add('hidden');
  }

  document.getElementById('open-cmd-palette-btn').addEventListener('click', openCommandPalette);
  document.getElementById('close-cmd-palette').addEventListener('click', closeCommandPalette);
  document.getElementById('cmd-palette-input').addEventListener('input', () => {
    state.cmdPaletteIdx = 0;
    renderCommandPalette();
  });
  document.getElementById('cmd-palette-input').addEventListener('keydown', (e) => {
    if (e.key === 'Escape') { e.stopPropagation(); closeCommandPalette(); return; }
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (cmdCurrentItems.length > 0) state.cmdPaletteIdx = (state.cmdPaletteIdx + 1) % cmdCurrentItems.length;
      markPaletteSelection();
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (cmdCurrentItems.length > 0) state.cmdPaletteIdx = (state.cmdPaletteIdx - 1 + cmdCurrentItems.length) % cmdCurrentItems.length;
      markPaletteSelection();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const chosen = cmdCurrentItems[state.cmdPaletteIdx];
      if (chosen) { closeCommandPalette(); chosen.run(); }
    }
  });
  document.getElementById('cmd-palette-results').addEventListener('click', (e) => {
    const btn = e.target.closest('[data-cmd-idx]');
    if (!btn) return;
    const chosen = cmdCurrentItems[Number(btn.dataset.cmdIdx)];
    if (chosen) { closeCommandPalette(); chosen.run(); }
  });

  document.getElementById('toggle-theme-btn').addEventListener('click', () => {
    cycleTheme();
    showToast(`Theme: ${state.theme}`);
  });
  document.getElementById('toggle-focus-btn').addEventListener('click', () => {
    applyFocusMode(!state.focusMode);
    showToast(`Focus mode ${state.focusMode ? 'on' : 'off'}`);
  });
  document.getElementById('taint-badge').addEventListener('click', openDeclassifyModal);
  document.getElementById('close-app-dialog-modal').addEventListener('click', () => settleActiveDialog(null));
  document.getElementById('close-declassify-modal').addEventListener('click', () => {
    document.getElementById('declassify-modal').classList.add('hidden');
  });
  document.getElementById('declassify-cancel-btn').addEventListener('click', () => {
    document.getElementById('declassify-modal').classList.add('hidden');
  });
  document.getElementById('declassify-submit-btn').addEventListener('click', async () => {
    const sid = activeSessionId();
    if (!sid) return;
    const scope = (document.getElementById('declassify-scope-select') || {}).value || 'all';
    const justification = ((document.getElementById('declassify-justification') || {}).value || '').trim()
      || 'Operator reviewed external data and approved declassification';
    try {
      await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/declassify`, {
        method: 'POST',
        body: JSON.stringify({ scope, justification }),
      });
      document.getElementById('declassify-modal').classList.add('hidden');
      await refreshSnapshot(false);
      showToast(`Allowed in this chat (${scope})`);
    } catch (err) { showToast(err.message, true); }
  });
  document.getElementById('close-compare-modal').addEventListener('click', () => {
    document.getElementById('compare-approaches-modal').classList.add('hidden');
  });
  document.getElementById('compare-approaches-grid').addEventListener('click', async (e) => {
    const pickBtn = e.target.closest('[data-pick-winner-task]');
    if (!pickBtn) return;
    const winnerId = pickBtn.dataset.pickWinnerTask;
    const epicId = pickBtn.dataset.pickWinnerEpic;
    const ok = await openConfirmDialog({
      title: 'Land Winning Approach?',
      message: 'This lands the selected approach patch into the workspace and retires competing sibling tasks in this epic.',
      confirmLabel: '★ Pick Winner & Land',
    });
    if (!ok) return;
    try {
      const res = await apiFetch(`/api/board/tasks/${encodeURIComponent(winnerId)}/update`, {
        method: 'POST',
        body: JSON.stringify({ column: 'done' }),
      }, false);
      if (res && res.requeued) {
        showToast('Patch conflict detected — winning task requeued with conflict hunks', true);
      } else {
        const siblings = ((state.boardData && state.boardData.tasks) || [])
          .filter((t) => t.epic_id === epicId && t.id !== winnerId && t.column !== 'done');
        for (const sib of siblings) {
          try {
            await apiFetch(`/api/board/tasks/${encodeURIComponent(sib.id)}/delete`, {
              method: 'POST',
              body: '{}',
            }, false);
          } catch (_) {}
        }
        const landedCount = Array.isArray(res && res.applied_files) ? res.applied_files.length : 0;
        showToast(landedCount > 0
          ? `Landed winning approach (${landedCount} file(s)) & retired ${siblings.length} sibling(s)`
          : `Marked winning approach done & retired ${siblings.length} sibling(s)`);
      }
      document.getElementById('compare-approaches-modal').classList.add('hidden');
      await refreshBoard();
      await refreshAttention();
      renderView();
    } catch (err) { showToast(err.message, true); }
  });
  document.getElementById('open-help-btn').addEventListener('click', openHelpModal);
  document.getElementById('close-help-modal').addEventListener('click', closeHelpModal);

  document.querySelectorAll('.modal-backdrop').forEach((backdrop) => {
    backdrop.addEventListener('click', (e) => {
      if (e.target !== backdrop || backdrop.id === 'auth-gate') return;
      if (backdrop.id === 'app-dialog-modal') {
        settleActiveDialog(null);
        return;
      }
      backdrop.classList.add('hidden');
      if (backdrop.id === 'cmd-palette-modal') state.cmdPaletteOpen = false;
      if (backdrop.id === 'worker-inspector-modal') state.workerInspectTaskId = null;
    });
  });

  const dialogs = Array.from(document.querySelectorAll('.modal-backdrop'));
  const stack = [];
  const shell = document.querySelector('.app-shell');
  for (const dialog of dialogs) {
    const heading = dialog.querySelector('h2, strong');
    if (heading) {
      heading.id ||= dialog.id + '-heading';
      dialog.setAttribute('aria-labelledby', heading.id);
    } else {
      dialog.setAttribute('aria-label', 'Quick jump');
    }
    new MutationObserver(() => {
      const index = stack.findIndex(entry => entry.dialog === dialog);
      const visible = !dialog.classList.contains('hidden');
      if (visible === (index >= 0)) return;
      if (visible) stack.push({ dialog, previous: document.activeElement });
      const closed = visible ? null : stack.splice(index, 1)[0];
      const top = stack.at(-1)?.dialog;
      shell.inert = Boolean(top);
      stack.forEach(({dialog: d}, i) => {
        d.inert = d !== top;
        d.style.zIndex = String(120 + i);
      });
      if (closed && closed.previous?.isConnected && (!top || top.contains(closed.previous))) closed.previous.focus();
      else top?.querySelector('input:not([disabled]):not([type=hidden]),button:not([disabled])')?.focus();
    }).observe(dialog, { attributes: true, attributeFilter: ['class'] });
  }

  document.addEventListener('keydown', (e) => {
    if (e.defaultPrevented || document.querySelector('dialog[open]')) return;
    const top = stack.at(-1)?.dialog;
    if (top) {
      if (e.key === 'Escape' && top.id !== 'auth-gate') top.click();
      if (e.key === 'Tab') {
        const stops = [...top.querySelectorAll('button, input, textarea, select, a[href], [tabindex]')]
          .filter(el => el.tabIndex >= 0 && !el.disabled && el.getClientRects().length);
        const first = stops[0], last = stops.at(-1);
        if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last?.focus(); }
        else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first?.focus(); }
      }
      if ((e.ctrlKey || e.metaKey) && e.key === 'k') {
        e.preventDefault();
        if (state.cmdPaletteOpen) closeCommandPalette();
      }
      return;
    }
    if (state.view === 'chat' && !state.editingTurn && !e.isComposing) {
      if (e.altKey && ['ArrowUp', 'ArrowDown'].includes(e.key)) {
        e.preventDefault();
        return jumpPrompt(e.key === 'ArrowUp' ? -1 : 1);
      }
      if (e.ctrlKey && !e.altKey && !e.shiftKey && ['p','y'].includes(e.key)) {
        e.preventDefault();
        return e.key === 'p' ? browsePrompts() : copyReply();
      }
    }
    if (e.key === 'Escape' && document.body.classList.contains('nav-open')) {
      toggleNav(false);
      navButton.focus();
      return;
    }
    if (e.key === 'Escape' && compactLayout.matches && state.drawerOpen) {
      document.getElementById('toggle-drawer-btn').click();
      return;
    }
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      if (state.cmdPaletteOpen) closeCommandPalette();
      else openCommandPalette();
      return;
    }
    if ((e.metaKey || e.ctrlKey) && e.key === '.') {
      e.preventDefault();
      applyFocusMode(!state.focusMode);
      showToast(`Focus mode ${state.focusMode ? 'on' : 'off'}`);
      return;
    }
    if (e.ctrlKey && e.key === '`') {
      e.preventDefault();
      setConsoleOpen(!state.consoleOpen);
      return;
    }
    const active = document.activeElement;
    const isTyping = active && (
      active.tagName === 'INPUT'
      || active.tagName === 'TEXTAREA'
      || active.tagName === 'SELECT'
      || active.isContentEditable
    );
    if (e.key === '?' && !e.metaKey && !e.ctrlKey && !e.altKey && !isTyping) {
      e.preventDefault();
      openHelpModal();
      return;
    }
    if (e.key === 'Escape') {
      if (state.editingTurn) {
        state.editingTurn = null;
        if (state.view === 'bot') renderBotMessages(false);
        else renderChatMessages(false);
        return;
      }
      const slashPopup = document.getElementById('slash-popup');
      if (slashPopup && !slashPopup.classList.contains('hidden')) {
        slashPopup.classList.add('hidden');
        state.slashMatches = [];
        return;
      }
      if (state.cmdPaletteOpen) {
        closeCommandPalette();
        return;
      }
      const streamInfo = activeStreamInfo();
      if (streamInfo && streamInfo.running) {
        e.preventDefault();
        stopActiveGeneration();
      }
    }
  });

  hydratePersistedConsoleLogs();
  renderDevConsole();
  authenticate(loadInitialToken());
})();
