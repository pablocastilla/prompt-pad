use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use qrcode::{EcLevel, QrCode, render::svg};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, OnceCell};

use crate::app_state::{AppState, OpenCodeServerOverride};
use crate::opencode_sessions::{find_open_code_db, now_ms, read_opencode_sessions};
use crate::session_types::{
    OpenCodeActivityType, OpenCodeInteractions, OpenCodePermissionRequest, OpenCodeQuestionInfo,
    OpenCodeQuestionOption, OpenCodeQuestionRequest,
};
use crate::types::{RemoteQrInfo, RemoteServerInfo, SendMessageResult};

const REMOTE_PORT: u16 = 4127;
const TOKEN_HEADER: &str = "x-prompt-pad-key";
const LIST_TIMEOUT_MS: u64 = 2500;
const SEND_TIMEOUT_MS: u64 = 10_000;

const THEME_CSS: &str = r#"
  :root, [data-theme="dark"] { --bg: #09090b; --panel: #18181b; --border: #27272a; --text: #f4f4f5;
    --text2: #a1a1aa; --accent: #818cf8; --accent-dim: rgba(129,140,248,.15); --accent-t: #fff;
    --danger: #f87171; --ok: #34d399; --warn: #fbbf24; }
  [data-theme="light"] { --bg: #fafafa; --panel: #f4f4f5; --border: #e4e4e7; --text: #18181b;
    --text2: #52525b; --accent: #6366f1; --accent-dim: rgba(99,102,241,.12); --accent-t: #fff;
    --danger: #ef4444; --ok: #059669; --warn: #b45309; }
  [data-theme="gaudy"] { --bg: #140418; --panel: #210a29; --border: rgba(255,196,228,.18); --text: #d8fff6;
    --text2: #ffd0ea; --accent: #ff78c8; --accent-dim: rgba(255,120,200,.14); --accent-t: #2f0d29;
    --danger: #ff597d; --ok: #00ffcc; --warn: #ffe28a; }
  [data-theme="cyberpunk"] { --bg: #060913; --panel: rgba(8,14,25,.94); --border: rgba(80,226,255,.2); --text: #dff8ff;
    --text2: #8cb6c8; --accent: #47e9ff; --accent-dim: rgba(71,233,255,.14); --accent-t: #051018;
    --danger: #ff4d8f; --ok: #5eead4; --warn: #ffe28a; }
"#;

const INDEX_HTML: &str = r#"<!DOCTYPE html>
<html lang="en" data-theme="__THEME__">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>Prompt Pad Sessions</title>
<style>
__THEME_CSS__
  * { box-sizing: border-box; margin: 0; }
  body { background: var(--bg); color: var(--text); font-family: 'Segoe UI', system-ui, sans-serif; padding: 14px; }
  .toolbar { display: flex; align-items: baseline; justify-content: space-between; gap: 10px; margin-bottom: 12px; }
  .toolbar h1 { font-size: 18px; }
  .toolbar p { color: var(--text2); font-size: 12px; }
  .status { color: var(--text2); font-size: 11px; text-align: right; }
  .error { padding: 10px; color: var(--danger); border: 1px solid var(--danger); border-radius: 8px; margin-bottom: 10px; font-size: 12px; overflow-wrap: anywhere; }
  .empty { text-align: center; padding: 30px 10px; color: var(--text2); }
  .controls { display: flex; gap: 8px; margin-bottom: 12px; }
  .controls input[type=search] { flex: 1; padding: 10px 12px; background: var(--panel); color: var(--text);
    border: 1px solid var(--border); border-radius: 8px; font-size: 16px; }
  .sessions { display: flex; flex-direction: column; gap: 12px; }
  .session { border: 1px solid var(--border); border-radius: 10px; background: var(--panel); overflow: hidden; }
  .session-header { padding: 12px 14px; border-bottom: 1px solid var(--border); cursor: pointer; user-select: none; }
  .session-title { display: flex; justify-content: space-between; gap: 8px; align-items: center; }
  .session-title h3 { font-size: 14px; line-height: 1.4; overflow-wrap: anywhere; }
  .session-meta { font-size: 11px; color: var(--text2); margin-top: 6px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .session-model { color: var(--accent); }
  .child-badge { display: inline-block; font-size: 10px; font-weight: 700; padding: 2px 6px; border-radius: 5px;
    background: var(--border); color: var(--text2); text-transform: uppercase; letter-spacing: .03em; margin-right: 6px; }
  .agent-name { color: var(--accent); }
  .status-row { display: flex; gap: 8px; align-items: center; margin-top: 8px; }
  .status-pill { font-size: 11px; font-weight: 600; padding: 4px 8px; border-radius: 5px; background: var(--border); }
  .status-working { color: var(--accent); background: var(--accent-dim); }
  .status-completed { color: var(--ok); }
  .status-error { color: var(--danger); }
  .status-waiting { color: var(--warn); }
  .status-unknown { color: var(--text2); }
  .chevron { color: var(--text2); font-size: 12px; flex-shrink: 0; transition: transform .15s; }
  .open .chevron { transform: rotate(180deg); }
  .activity { display: none; padding: 12px 14px; }
  .open .activity { display: block; }
  .event { margin-bottom: 12px; }
  .event-label { font-size: 11px; color: var(--accent); font-weight: 600; margin-bottom: 4px; }
  .event p { white-space: pre-wrap; font-size: 12px; line-height: 1.6; overflow-wrap: anywhere; }
  .event-tool { padding: 8px; border-left: 2px solid var(--border); background: var(--bg); border-radius: 4px; }
  .event-tool p { color: var(--text2); }
  .event-role-system .event-text { color: var(--text2); font-size: 11px; }
  .event-code { font-family: ui-monospace, monospace; font-size: 11px; line-height: 1.55; white-space: pre-wrap;
    overflow-wrap: anywhere; background: var(--bg); border: 1px solid var(--border); border-radius: 6px;
    padding: 8px 10px; margin: 6px 0 0; max-height: 320px; overflow: auto; color: var(--text); }
  .event-output { color: var(--text2); }
  .event-output.error { color: var(--danger); border-color: var(--danger); }
  .event-fold { margin-top: 6px; }
  .event-fold > summary { cursor: pointer; font-size: 11px; color: var(--text2); padding: 3px 0; }
  .event-reasoning { margin-bottom: 8px; }
  .event-reasoning > summary { cursor: pointer; font-size: 11px; color: var(--accent); font-weight: 600; }
  .event-reasoning .event-text { margin-top: 4px; padding-left: 10px; border-left: 2px solid var(--border); color: var(--text2); }
  .source-badge { display: inline-block; font-size: 10px; font-weight: 600; padding: 2px 6px; border-radius: 5px;
    background: var(--accent-dim); color: var(--accent); margin-left: 6px; flex-shrink: 0; }
  .event-goto { margin-top: 6px; padding: 6px 10px; border: 1px solid var(--border); border-radius: 6px;
    background: var(--accent-dim); color: var(--accent); font-weight: 600; cursor: pointer; font-size: 12px; }
  .event-text { font-size: 12px; line-height: 1.6; overflow-wrap: anywhere; }
  .event-text p { margin: 0; }
  .event-text p + p { margin-top: 8px; }
  .event-text h1, .event-text h2, .event-text h3, .event-text h4, .event-text h5, .event-text h6 { margin: 10px 0 6px; font-size: 13px; }
  .event-text h1 { font-size: 15px; }
  .event-text h2 { font-size: 14px; }
  .event-text ul, .event-text ol { margin: 6px 0; padding-left: 22px; }
  .event-text li { margin: 3px 0; }
  .event-text blockquote { margin: 6px 0; padding: 2px 10px; border-left: 3px solid var(--border); color: var(--text2); }
  .event-text hr { border: none; border-top: 1px solid var(--border); margin: 10px 0; }
  .event-text code { font-family: ui-monospace, monospace; font-size: 11px; background: var(--bg); border: 1px solid var(--border); border-radius: 4px; padding: 1px 5px; }
  .event-text pre { background: var(--bg); border: 1px solid var(--border); border-radius: 6px; padding: 9px 11px; overflow-x: auto; margin: 8px 0; }
  .event-text pre code { padding: 0; border: none; background: transparent; white-space: pre; font-size: 11px; line-height: 1.6; }
  .event-text a { color: var(--accent); text-decoration: underline; }
  .interactions { padding: 0 14px; }
  .interactions:not(:empty) { padding: 12px 14px; border-bottom: 1px solid var(--border); background: var(--accent-dim); }
  .interaction { margin-bottom: 12px; }
  .interaction:last-child { margin-bottom: 0; }
  .q-header { font-size: 11px; font-weight: 700; text-transform: uppercase; letter-spacing: .04em; color: var(--accent); margin-bottom: 4px; }
  .q-text { font-size: 13px; line-height: 1.55; margin-bottom: 8px; overflow-wrap: anywhere; }
  .q-item + .q-item { margin-top: 12px; padding-top: 12px; border-top: 1px dashed var(--border); }
  .q-options { display: flex; flex-direction: column; gap: 6px; }
  .q-opt { display: flex; align-items: flex-start; gap: 8px; padding: 8px 10px; border: 1px solid var(--border);
    border-radius: 8px; background: var(--panel); font-size: 13px; cursor: pointer; }
  .q-opt input { margin-top: 2px; flex-shrink: 0; }
  .q-opt-label { font-weight: 600; }
  .q-opt-desc { display: block; color: var(--text2); font-size: 11px; margin-top: 2px; }
  .q-custom { width: 100%; margin-top: 8px; padding: 10px 12px; background: var(--panel); color: var(--text);
    border: 1px solid var(--border); border-radius: 8px; font-size: 16px; }
  .interaction-reply { margin-top: 10px; padding: 10px 16px; border: none; border-radius: 8px; background: var(--accent);
    color: var(--accent-t); font-weight: 600; cursor: pointer; font-size: 14px; }
  .interaction-reply:disabled { opacity: .5; cursor: default; }
  .interaction.permission .event-code { color: var(--danger); }
  .perm-actions { display: flex; flex-wrap: wrap; gap: 8px; }
  .perm-actions .interaction-reply { margin-top: 0; }
  .perm-actions .interaction-reply[data-reply="reject"] { background: transparent; color: var(--danger); border: 1px solid var(--danger); }
  .perm-actions .interaction-reply[data-reply="always"] { background: var(--panel); color: var(--accent); border: 1px solid var(--accent); }
  .mini-compose { display: flex; gap: 8px; margin-top: 12px; }
  .mini-compose input[type=text] { flex: 1; min-width: 0; padding: 10px 12px; background: var(--bg);
    color: var(--text); border: 1px solid var(--border); border-radius: 8px; font-size: 16px; }
  .mini-compose button { padding: 10px 14px; border: none; border-radius: 8px; background: var(--accent);
    color: var(--accent-t); font-weight: 600; cursor: pointer; font-size: 14px; }
  .mini-compose button:disabled { opacity: .5; cursor: default; }
  .mini-note { font-size: 11px; margin-top: 6px; color: var(--text2); }
  .mini-note.ok { color: var(--ok); }
  .mini-note.error { color: var(--danger); }
</style>
</head>
<body>
<div class="toolbar"><div><h1>▥ Prompt Pad Sessions</h1><p>Read-only monitor · refresh every 5 s</p></div>
<div class="status" id="status"></div></div>
<div class="error" id="error" hidden></div>
<div class="controls"><input type="search" id="search" placeholder="Search sessions…" autocomplete="off"></div>
<div class="sessions" id="sessions"></div>
<div class="empty" id="empty" hidden>No sessions found</div>
<script>
const $ = id => document.getElementById(id);
const KEY = new URLSearchParams(location.search).get('key') || '';
const withKey = path => path + (path.includes('?') ? '&' : '?') + 'key=' + encodeURIComponent(KEY);
const state = { sessions: [], open: new Set(JSON.parse(sessionStorage.getItem('pp-open') || '[]')), filter: '',
  details: new Set(JSON.parse(sessionStorage.getItem('pp-details') || '[]')), notes: {}, sendEnabled: false };
const detailOpen = key => state.details.has(key) ? ' open' : '';
document.addEventListener('toggle', event => {
  const el = event.target;
  const key = el && el.getAttribute ? el.getAttribute('data-dk') : '';
  if (!key) return;
  if (el.open) state.details.add(key); else state.details.delete(key);
  sessionStorage.setItem('pp-details', JSON.stringify([...state.details]));
}, true);
const pill = s => '<span class="status-pill status-' + s + '">' + s + '</span>';
const NL = String.fromCharCode(10);
function esc(text) { const d = document.createElement('div'); d.textContent = text == null ? '' : String(text); return d.innerHTML; }
function noteLine(id) {
  const n = state.notes[id];
  if (!n) return '';
  if (Date.now() - n.at > 15000) { delete state.notes[id]; return ''; }
  return '<div class="mini-note ' + n.cls + '">' + esc(n.text) + '</div>';
}
function questionBlock(q) {
  const items = (q.questions || []).map((info, qi) => {
    const type = info.multiple ? 'checkbox' : 'radio';
    const options = (info.options || []).map(o =>
      '<label class="q-opt"><input type="' + type + '" name="q-' + esc(q.id) + '-' + qi +
        '" data-key="' + esc(q.id + ':' + qi + ':' + o.label) + '" value="' + esc(o.label) + '">' +
      '<span><span class="q-opt-label">' + esc(o.label) + '</span>' +
      (o.description ? '<span class="q-opt-desc">' + esc(o.description) + '</span>' : '') + '</span></label>').join('');
    const custom = info.custom ? '<input type="text" class="q-custom" data-key="' + esc(q.id + ':' + qi + ':custom') +
      '" placeholder="Type your answer…" autocomplete="off">' : '';
    return '<div class="q-item"><div class="q-header">' + esc(info.header || 'Question') + '</div>' +
      '<div class="q-text">' + esc(info.question || '') + '</div>' +
      '<div class="q-options">' + options + '</div>' + custom + '</div>';
  }).join('');
  return '<div class="interaction question" data-kind="question" data-req="' + esc(q.id) + '">' + items +
    '<button type="button" class="interaction-reply" data-kind="question" data-req="' + esc(q.id) + '">Answer</button>' +
    noteLine(q.id) + '</div>';
}
function permissionBlock(p) {
  const detail = [p.permission, (p.patterns || []).join(NL)].filter(Boolean).join(NL);
  return '<div class="interaction permission" data-kind="permission" data-req="' + esc(p.id) + '">' +
    '<div class="q-header">Permission required</div>' +
    '<pre class="event-code">' + esc(detail) + '</pre>' +
    '<div class="perm-actions">' +
    '<button type="button" class="interaction-reply" data-kind="permission" data-req="' + esc(p.id) + '" data-reply="once">Allow once</button>' +
    '<button type="button" class="interaction-reply" data-kind="permission" data-req="' + esc(p.id) + '" data-reply="always">Allow always</button>' +
    '<button type="button" class="interaction-reply" data-kind="permission" data-req="' + esc(p.id) + '" data-reply="reject">Reject</button>' +
    '</div>' + noteLine(p.id) + '</div>';
}
function interactionsHtml(s) {
  return (s.questions || []).map(questionBlock).concat((s.permissions || []).map(permissionBlock)).join('');
}
function render() {
  const q = state.filter.toLowerCase();
  const shown = state.sessions.filter(s => (s.title + ' ' + s.directory + ' ' + s.model).toLowerCase().includes(q));
  const typing = new Map();
  let focused = null;
  document.querySelectorAll('form.mini-compose').forEach(f => {
    typing.set('m:' + f.getAttribute('data-for'), f.querySelector('input').value);
    if (document.activeElement === f.querySelector('input')) focused = 'm:' + f.getAttribute('data-for');
  });
  document.querySelectorAll('.q-custom').forEach(inp => {
    typing.set('k:' + inp.getAttribute('data-key'), inp.value);
    if (document.activeElement === inp) focused = 'k:' + inp.getAttribute('data-key');
  });
  document.querySelectorAll('.interaction input[type=checkbox], .interaction input[type=radio]').forEach(inp => {
    if (inp.checked) typing.set('s:' + inp.getAttribute('data-key'), '1');
  });
  $('sessions').innerHTML = shown.map(s => {
    const isOpen = state.open.has(s.id);
    const sourceLabel = s.source === 'antigravity' ? 'Antigravity'
      : s.source === 'claude-code' ? 'Claude Code'
      : s.source === 'codex' ? 'Codex' : 'OpenCode';
    const events = (s.activity || []).map((a, ai) => {
      const label = a.type === 'tool' ? (a.tool || 'tool')
        : (a.role === 'user' ? 'You' : a.role === 'system' ? 'System'
        : (a.role && a.role !== 'assistant' ? a.role : sourceLabel));
      const eventKey = s.id + ':' + (a.id || '#' + ai);
      let body = '';
      if (a.type === 'text') {
        if (a.reasoning) {
          const reasonKey = eventKey + ':reason';
          body += '<details class="event-reasoning" data-dk="' + esc(reasonKey) + '"' + detailOpen(reasonKey) +
            '><summary>Reasoning</summary><div class="event-text">' + (a.reasoningHtml || esc(a.reasoning)) + '</div></details>';
        }
        if (a.text) body += a.html ? '<div class="event-text">' + a.html + '</div>' : '<p>' + esc(a.text) + '</p>';
      } else {
        if (a.text && a.text !== a.input) body += '<p>' + esc(a.text) + '</p>';
        if (a.input) body += '<pre class="event-code">' + esc(a.input) + '</pre>';
        if (a.output) {
          const code = '<pre class="event-code event-output' + (a.status === 'error' ? ' error' : '') + '">' + esc(a.output) + '</pre>';
          const lines = String(a.output).split(NL).length;
          if (String(a.output).length > 600 || lines > 10) {
            const outKey = eventKey + ':out';
            body += '<details class="event-fold" data-dk="' + esc(outKey) + '"' + detailOpen(outKey) +
              '><summary>Result · ' + lines + ' lines</summary>' + code + '</details>';
          } else {
            body += code;
          }
        }
        if (a.childId) body += '<button type="button" class="event-goto" data-goto="' + esc(a.childId) + '">↳ Open sub-session</button>';
      }
      return '<div class="event ' + (a.type === 'tool' ? 'event-tool' : '') + ' event-role-' + esc(a.role || 'none') + '"><div class="event-label">' +
        esc(label) + '</div>' + body + '</div>';
    }).join('');
    const composer = state.sendEnabled && s.source === 'opencode' ?
      '<form class="mini-compose" data-for="' + esc(s.id) + '"><input type="text" placeholder="Message this session…" autocomplete="off">' +
      '<button type="submit">Send</button></form>' + noteLine(s.id) : '';
    return '<article class="session' + (isOpen ? ' open' : '') + '" data-id="' + esc(s.id) + '">' +
      '<div class="session-header" onclick="toggle(this.parentElement)"><div class="session-title"><h3>' +
      esc(s.title || s.id) + '</h3>' + (s.source && s.source !== 'opencode'
        ? '<span class="source-badge">' + esc(sourceLabel) + '</span>' : '') + '<span class="chevron">▼</span></div>' +
      '<div class="session-meta" title="' + esc(s.directory) + '">' + esc(s.directory) + '</div>' +
      (s.parentId ? '<div class="session-meta" title="' + esc(s.parentId) + '"><span class="child-badge">Sub-session</span>' +
        (s.agent ? '<span class="agent-name">' + esc(s.agent) + '</span>' : '') + '</div>' : '') +
      '<div class="session-meta session-model">' + esc(s.model || 'no model') + '</div>' +
      '<div class="status-row">' + pill(s.status) +
      '<span class="session-meta">' + new Date(s.updatedAt).toLocaleTimeString() + '</span></div></div>' +
      '<div class="interactions">' + interactionsHtml(s) + '</div>' +
      '<div class="activity">' + (events || '<div class="event"><p>No activity</p></div>') + composer + '</div></article>';
  }).join('');
  document.querySelectorAll('form.mini-compose').forEach(wrap => {
    const k = 'm:' + wrap.getAttribute('data-for');
    const input = wrap.querySelector('input');
    if (typing.has(k)) input.value = typing.get(k);
    if (k === focused) { input.focus(); input.setSelectionRange(input.value.length, input.value.length); }
  });
  document.querySelectorAll('.q-custom').forEach(inp => {
    const k = 'k:' + inp.getAttribute('data-key');
    if (typing.has(k)) inp.value = typing.get(k);
    if (k === focused) { inp.focus(); inp.setSelectionRange(inp.value.length, inp.value.length); }
  });
  document.querySelectorAll('.interaction input[type=checkbox], .interaction input[type=radio]').forEach(inp => {
    if (typing.get('s:' + inp.getAttribute('data-key')) === '1') inp.checked = true;
  });
  $('status').textContent = shown.length + ' session' + (shown.length === 1 ? '' : 's') + ' · updated ' + new Date().toLocaleTimeString();
}
function toggle(el) {
  const id = el.getAttribute('data-id');
  state.open.has(id) ? state.open.delete(id) : state.open.add(id);
  sessionStorage.setItem('pp-open', JSON.stringify([...state.open]));
  el.classList.toggle('open');
}
async function poll() {
  try {
    const res = await fetch(withKey('/api/sessions'));
    if (!res.ok) throw new Error('HTTP ' + res.status);
    const data = await res.json();
    state.sessions = data.sessions || [];
    if (data.theme) document.documentElement.setAttribute('data-theme', data.theme);
    $('error').hidden = true;
    state.sendEnabled = data.sendEnabled !== false;
  } catch (err) {
    $('error').textContent = 'Error fetching sessions: ' + err.message;
    $('error').hidden = false;
  }
  render();
}
$('search').addEventListener('input', e => { state.filter = e.target.value; render(); });
document.addEventListener('submit', async e => {
  const form = e.target.closest('form.mini-compose');
  if (!form) return;
  e.preventDefault();
  const sessionId = form.getAttribute('data-for');
  const input = form.querySelector('input');
  const button = form.querySelector('button');
  const text = input.value.trim();
  if (!text) return;
  button.disabled = true;
  try {
    const res = await fetch(withKey('/api/send'), {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text, sessionId }),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.error || 'HTTP ' + res.status);
    state.notes[sessionId] = { cls: 'ok', text: 'Sent to ' + (data.title || sessionId), at: Date.now() };
    input.value = '';
    poll();
  } catch (err) {
    state.notes[sessionId] = { cls: 'error', text: 'Send failed: ' + err.message, at: Date.now() };
    render();
  } finally { button.disabled = false; }
});
document.addEventListener('click', async e => {
  const goto = e.target.closest('[data-goto]');
  if (goto) {
    e.preventDefault();
    const id = goto.getAttribute('data-goto');
    const target = document.querySelector('.session[data-id="' + CSS.escape(id) + '"]');
    if (target) {
      state.open.add(id);
      sessionStorage.setItem('pp-open', JSON.stringify([...state.open]));
      target.classList.add('open');
      target.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
    return;
  }
  const btn = e.target.closest('.interaction-reply');
  if (!btn) return;
  e.preventDefault();
  const kind = btn.getAttribute('data-kind');
  const requestId = btn.getAttribute('data-req');
  const payload = { kind, requestId };
  if (kind === 'permission') {
    payload.reply = btn.getAttribute('data-reply');
  } else {
    const box = btn.closest('.interaction');
    payload.answers = [...box.querySelectorAll('.q-item')].map(item => {
      const picked = [...item.querySelectorAll('input[type=checkbox]:checked, input[type=radio]:checked')].map(i => i.value);
      const custom = item.querySelector('.q-custom');
      if (custom && custom.value.trim()) picked.push(custom.value.trim());
      return picked;
    });
  }
  [...document.querySelectorAll('.interaction-reply[data-req="' + requestId + '"]')].forEach(b => { b.disabled = true; });
  try {
    const res = await fetch(withKey('/api/interaction/reply'), {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.error || 'HTTP ' + res.status);
  } catch (err) {
    state.notes[requestId] = { cls: 'error', text: 'Reply failed: ' + err.message, at: Date.now() };
  }
  poll();
});
poll();
setInterval(poll, 5000);
</script>
</body>
</html>"#;

// ── Self-contained Markdown Renderer (matches electron/markdown.ts) ──────────

fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_inline(text: &str) -> String {
    static CODE_RE: OnceLock<Regex> = OnceLock::new();
    static BOLD_RE: OnceLock<Regex> = OnceLock::new();
    static EM_STAR_RE: OnceLock<Regex> = OnceLock::new();
    static EM_UNDER_RE: OnceLock<Regex> = OnceLock::new();
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    static AUTOLINK_RE: OnceLock<Regex> = OnceLock::new();

    let code_re = CODE_RE.get_or_init(|| Regex::new(r"`([^`]+)`").unwrap());
    let bold_re = BOLD_RE.get_or_init(|| Regex::new(r"\*\*([^*]+)\*\*").unwrap());
    let em_star_re = EM_STAR_RE.get_or_init(|| Regex::new(r"(^|[\s(])\*([^*\s][^*]*)\*").unwrap());
    let em_under_re = EM_UNDER_RE.get_or_init(|| Regex::new(r"(^|[\s(])_([^_\s][^_]*)_").unwrap());
    let link_re = LINK_RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]\(([^)\s]+)\)").unwrap());
    let autolink_re = AUTOLINK_RE.get_or_init(|| {
        Regex::new(r#"(^|[\s(])((?:https?://)[^\s<>"')]+[^\s<>"').,;:!?)])"#).unwrap()
    });

    let mut out = escape_html(text);
    for _ in 0..6 {
        let mut changed = false;
        let next = code_re.replace_all(&out, "<code>$1</code>").into_owned();
        if next != out {
            out = next;
            changed = true;
        }
        let next = bold_re.replace_all(&out, "<strong>$1</strong>").into_owned();
        if next != out {
            out = next;
            changed = true;
        }
        let next = em_star_re.replace_all(&out, "$1<em>$2</em>").into_owned();
        if next != out {
            out = next;
            changed = true;
        }
        let next = em_under_re.replace_all(&out, "$1<em>$2</em>").into_owned();
        if next != out {
            out = next;
            changed = true;
        }
        let next = link_re
            .replace_all(
                &out,
                r#"<a href="$2" target="_blank" rel="noreferrer noopener">$1</a>"#,
            )
            .into_owned();
        if next != out {
            out = next;
            changed = true;
        }
        if !changed {
            break;
        }
    }

    autolink_re
        .replace_all(
            &out,
            r#"${1}<a href="$2" target="_blank" rel="noreferrer noopener">$2</a>"#,
        )
        .into_owned()
}

fn render_markdown(source: &str) -> String {
    static FENCE_OPEN_RE: OnceLock<Regex> = OnceLock::new();
    static FENCE_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
    static HEADING_RE: OnceLock<Regex> = OnceLock::new();
    static HR_RE: OnceLock<Regex> = OnceLock::new();
    static UL_RE: OnceLock<Regex> = OnceLock::new();
    static OL_RE: OnceLock<Regex> = OnceLock::new();
    static OL_START_RE: OnceLock<Regex> = OnceLock::new();
    static STRUCTURAL_RE: OnceLock<Regex> = OnceLock::new();
    static QUOTE_PREFIX_RE: OnceLock<Regex> = OnceLock::new();

    let fence_open_re = FENCE_OPEN_RE.get_or_init(|| Regex::new(r"^\s*```(\w*)\s*$").unwrap());
    let fence_close_re = FENCE_CLOSE_RE.get_or_init(|| Regex::new(r"^\s*```\s*$").unwrap());
    let heading_re = HEADING_RE.get_or_init(|| Regex::new(r"^(#{1,6})\s+(.*)$").unwrap());
    let hr_re = HR_RE.get_or_init(|| Regex::new(r"^\s*(?:[-*_]\s*){3,}$").unwrap());
    let ul_re = UL_RE.get_or_init(|| Regex::new(r"^\s*[-*+]\s+(.*)$").unwrap());
    let ol_re = OL_RE.get_or_init(|| Regex::new(r"^\s*\d+[.)]\s+(.*)$").unwrap());
    let ol_start_re = OL_START_RE.get_or_init(|| Regex::new(r"^\s*(\d+)[.)]\s").unwrap());
    let structural_re = STRUCTURAL_RE.get_or_init(|| {
        Regex::new(r"^(\s*```|#{1,6}\s|>\s?|\s*[-*+]\s+|\s*\d+[.)]\s)").unwrap()
    });
    let quote_prefix_re = QUOTE_PREFIX_RE.get_or_init(|| Regex::new(r"^>\s?").unwrap());

    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut html: Vec<String> = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        let line = lines[index];
        if fence_open_re.is_match(line) {
            index += 1;
            let mut code: Vec<&str> = Vec::new();
            while index < lines.len() && !fence_close_re.is_match(lines[index]) {
                code.push(lines[index]);
                index += 1;
            }
            if index < lines.len() {
                index += 1;
            }
            html.push(format!(
                "<pre><code>{}</code></pre>",
                escape_html(&code.join("\n"))
            ));
            continue;
        }
        if let Some(caps) = heading_re.captures(line) {
            let level = caps.get(1).map(|m| m.as_str().len()).unwrap_or(1);
            let body = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            html.push(format!("<h{level}>{}</h{level}>", render_inline(body)));
            index += 1;
            continue;
        }
        if hr_re.is_match(line) {
            html.push("<hr>".to_string());
            index += 1;
            continue;
        }
        if line.starts_with('>') {
            let mut body: Vec<String> = Vec::new();
            while index < lines.len() && lines[index].starts_with('>') {
                body.push(quote_prefix_re.replace(lines[index], "").into_owned());
                index += 1;
            }
            html.push(format!(
                "<blockquote>{}</blockquote>",
                render_inline(&body.join(" "))
            ));
            continue;
        }
        if ul_re.is_match(line) {
            let mut items: Vec<String> = Vec::new();
            while index < lines.len()
                && let Some(caps) = ul_re.captures(lines[index])
            {
                let item = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                items.push(format!("<li>{}</li>", render_inline(item)));
                index += 1;
            }
            html.push(format!("<ul>{}</ul>", items.join("")));
            continue;
        }
        if let Some(start_caps) = ol_start_re.captures(line) {
            let start = start_caps
                .get(1)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(1);
            let mut items: Vec<String> = Vec::new();
            while index < lines.len()
                && let Some(caps) = ol_re.captures(lines[index])
            {
                let item = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                items.push(format!("<li>{}</li>", render_inline(item)));
                index += 1;
            }
            html.push(format!("<ol start=\"{start}\">{}</ol>", items.join("")));
            continue;
        }
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        let mut paragraph: Vec<&str> = Vec::new();
        while index < lines.len()
            && !lines[index].trim().is_empty()
            && !structural_re.is_match(lines[index])
        {
            paragraph.push(lines[index]);
            index += 1;
        }
        html.push(format!("<p>{}</p>", render_inline(&paragraph.join("\n"))));
    }

    html.join("")
}

// ── Theme & Settings Helpers ─────────────────────────────────────────────────

static REMOTE_THEME: OnceLock<StdMutex<String>> = OnceLock::new();

fn theme_store() -> &'static StdMutex<String> {
    REMOTE_THEME.get_or_init(|| StdMutex::new("dark".to_string()))
}

/// Updates the active desktop theme tracked by the remote sessions mobile UI.
pub fn set_remote_theme(theme: &str) {
    if !theme.is_empty()
        && let Ok(mut guard) = theme_store().lock()
    {
        *guard = theme.to_string();
    }
}

fn current_remote_theme() -> String {
    theme_store()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "dark".to_string())
}

/// Renders the single-page mobile HTML for the given theme.
pub fn render_index_html(theme: &str) -> String {
    let safe = match theme {
        "light" | "dark" | "gaudy" | "cyberpunk" => theme,
        _ => "dark",
    };
    INDEX_HTML
        .replace("__THEME__", safe)
        .replace("__THEME_CSS__", THEME_CSS)
}

fn read_settings_json(state: &AppState) -> Map<String, Value> {
    let local_path = state.app_dir.join("settings.json");
    let read_map = |p: &Path| -> Option<Map<String, Value>> {
        let raw = fs::read_to_string(p).ok()?;
        match serde_json::from_str::<Value>(&raw).ok()? {
            Value::Object(map) => Some(map),
            _ => None,
        }
    };
    let local = read_map(&local_path);
    if state.test_dir.is_some() {
        return local.unwrap_or_default();
    }
    let use_onedrive = local
        .as_ref()
        .and_then(|m| m.get("useOneDrive"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if use_onedrive
        && let Some(od_dir) = detect_onedrive_sync_dir()
        && let Some(od_map) = read_map(&od_dir.join("settings.json"))
    {
        return od_map;
    }
    local.unwrap_or_default()
}

fn detect_onedrive_sync_dir() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let candidates: Vec<PathBuf> = if cfg!(target_os = "windows") {
        let mut v = Vec::new();
        if let Ok(p) = std::env::var("OneDriveConsumer")
            && !p.is_empty()
        {
            v.push(PathBuf::from(p));
        }
        if let Ok(p) = std::env::var("OneDrive")
            && !p.is_empty()
        {
            v.push(PathBuf::from(p));
        }
        v.push(home.join("OneDrive"));
        v
    } else if cfg!(target_os = "macos") {
        vec![
            home.join("Library")
                .join("CloudStorage")
                .join("OneDrive-Personal"),
            home.join("OneDrive"),
        ]
    } else {
        vec![home.join("OneDrive")]
    };
    candidates
        .into_iter()
        .find(|p| p.exists())
        .map(|p| p.join("Apps").join("PromptPad"))
}

// ── OpenCode Server Discovery & API (v1 + v2) ───────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenCodeFlavor {
    V1,
    V2,
}

#[derive(Debug, Clone)]
struct OpenCodeAuth {
    username: String,
    password: String,
}

#[derive(Debug, Clone)]
struct OpenCodeServerTarget {
    base: String,
    flavor: OpenCodeFlavor,
    auth: Option<OpenCodeAuth>,
}

#[derive(Debug, Clone)]
struct FormFieldPlan {
    key: String,
    field_type: String,
    option_values: HashMap<String, Value>,
    default_value: Option<Value>,
}

#[derive(Debug, Clone)]
struct FormPlan {
    session_id: String,
    fields: Vec<FormFieldPlan>,
    question: OpenCodeQuestionRequest,
}

#[derive(Debug, Deserialize)]
struct V2FormOption {
    value: Value,
    label: String,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct V2FormField {
    key: String,
    #[serde(rename = "type")]
    field_type: String,
    title: Option<String>,
    description: Option<String>,
    options: Option<Vec<V2FormOption>>,
    custom: Option<bool>,
    hidden: Option<bool>,
    default: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct V2Form {
    id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    title: Option<String>,
    fields: Option<Vec<V2FormField>>,
}

#[derive(Debug, Deserialize)]
struct V2Permission {
    id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    action: String,
    resources: Option<Vec<String>>,
    save: Option<Vec<String>>,
    metadata: Option<HashMap<String, Value>>,
}

fn basic_auth_header(auth: Option<&OpenCodeAuth>) -> Option<String> {
    let a = auth?;
    if a.password.is_empty() {
        return None;
    }
    let user = if a.username.is_empty() {
        "opencode"
    } else {
        a.username.as_str()
    };
    Some(format!("Basic {}", BASE64.encode(format!("{user}:{}", a.password))))
}

fn http_client(timeout_ms: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn detect_opencode_flavor(base: &str, auth: Option<&OpenCodeAuth>) -> Option<OpenCodeFlavor> {
    let client = http_client(2000);
    for (path, flavor) in [
        ("/api/session", OpenCodeFlavor::V2),
        ("/session", OpenCodeFlavor::V1),
    ] {
        let mut req = client.get(format!("{base}{path}"));
        if let Some(hdr) = basic_auth_header(auth) {
            req = req.header("Authorization", hdr);
        }
        if let Ok(resp) = req.send().await
            && resp.status().is_success()
        {
            return Some(flavor);
        }
    }
    None
}

async fn request_opencode(
    target: &OpenCodeServerTarget,
    method: reqwest::Method,
    api_path: &str,
    body: Option<Value>,
    timeout_ms: u64,
) -> Result<Value, String> {
    let client = http_client(timeout_ms);
    let url = format!("{}{}", target.base, api_path);
    let mut req = client.request(method, &url);
    if let Some(hdr) = basic_auth_header(target.auth.as_ref()) {
        req = req.header("Authorization", hdr);
    }
    if let Some(b) = body {
        req = req.header("Content-Type", "application/json").json(&b);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    if !status.is_success() {
        let detail = resp.text().await.unwrap_or_default();
        return Err(format!("OpenCode API {}: {detail}", status.as_u16()));
    }
    if status == reqwest::StatusCode::NO_CONTENT {
        return Ok(json!({}));
    }
    let text = resp.text().await.unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    Ok(serde_json::from_str(&text).unwrap_or_else(|_| json!({})))
}

fn read_opencode_service_auth() -> Option<(OpenCodeAuth, Option<String>)> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let state_home = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("state"));
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));

    let mut candidates = vec![
        state_home.join("opencode").join("service.json"),
        config_home.join("opencode").join("service.json"),
    ];
    if let Ok(appdata) = std::env::var("APPDATA")
        && !appdata.trim().is_empty()
    {
        candidates.push(PathBuf::from(appdata).join("opencode").join("service.json"));
    }

    for file in candidates {
        let Ok(raw) = fs::read_to_string(&file) else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(pw) = obj.get("password").and_then(|v| v.as_str())
            && !pw.is_empty()
        {
            let username = obj
                .get("username")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("opencode")
                .to_string();
            let url = obj
                .get("url")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            return Some((
                OpenCodeAuth {
                    username,
                    password: pw.to_string(),
                },
                url,
            ));
        }
    }
    None
}

fn read_serve_auth(path: &Path) -> Option<(u16, OpenCodeAuth)> {
    let raw = fs::read_to_string(path).ok()?;
    let Value::Object(obj) = serde_json::from_str::<Value>(&raw).ok()? else {
        return None;
    };
    let port = obj.get("port").and_then(|v| v.as_u64())? as u16;
    let password = obj
        .get("password")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    let username = obj
        .get("username")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("opencode")
        .to_string();
    Some((port, OpenCodeAuth { username, password }))
}

fn form_to_question_plan(form: V2Form) -> Option<FormPlan> {
    let mut questions = Vec::new();
    let mut planned = Vec::new();
    for field in form.fields.unwrap_or_default() {
        if field.hidden.unwrap_or(false) || field.field_type == "external" {
            continue;
        }
        let title = field
            .title
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| form.title.clone().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "Question".to_string());
        let question = field.description.clone().unwrap_or_default();
        let mut option_values: HashMap<String, Value> = HashMap::new();
        let mut options: Vec<OpenCodeQuestionOption> = Vec::new();
        let mut multiple = false;
        let mut custom = false;

        if field.field_type == "boolean" {
            options.push(OpenCodeQuestionOption {
                label: "Yes".to_string(),
                description: String::new(),
                ..Default::default()
            });
            options.push(OpenCodeQuestionOption {
                label: "No".to_string(),
                description: String::new(),
                ..Default::default()
            });
            option_values.insert("Yes".to_string(), Value::Bool(true));
            option_values.insert("No".to_string(), Value::Bool(false));
        } else if field.field_type == "multiselect" {
            multiple = true;
            custom = field.custom.unwrap_or(false);
            for opt in field.options.unwrap_or_default() {
                options.push(OpenCodeQuestionOption {
                    label: opt.label.clone(),
                    description: opt.description.unwrap_or_default(),
                    ..Default::default()
                });
                option_values.insert(opt.label, opt.value);
            }
        } else if field.field_type == "string" {
            let opts = field.options.unwrap_or_default();
            custom = field.custom.unwrap_or(false) || opts.is_empty();
            for opt in opts {
                options.push(OpenCodeQuestionOption {
                    label: opt.label.clone(),
                    description: opt.description.unwrap_or_default(),
                    ..Default::default()
                });
                option_values.insert(opt.label, opt.value);
            }
        } else {
            custom = true;
        }

        questions.push(OpenCodeQuestionInfo {
            question,
            header: title,
            options,
            multiple: Some(multiple),
            custom: Some(custom),
            ..Default::default()
        });
        planned.push(FormFieldPlan {
            key: field.key,
            field_type: field.field_type,
            option_values,
            default_value: field.default,
        });
    }

    if questions.is_empty() {
        return None;
    }

    Some(FormPlan {
        session_id: form.session_id.clone(),
        fields: planned,
        question: OpenCodeQuestionRequest {
            id: form.id,
            session_id: form.session_id,
            questions,
            ..Default::default()
        },
    })
}

fn value_as_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn build_form_answer(plan: &FormPlan, answers: &[Vec<String>]) -> Map<String, Value> {
    let mut answer = Map::new();
    for (index, field) in plan.fields.iter().enumerate() {
        let picked = answers.get(index).cloned().unwrap_or_default();
        let option_picks: Vec<&String> = picked
            .iter()
            .filter(|label| field.option_values.contains_key(*label))
            .collect();
        let custom_text = picked
            .iter()
            .filter(|label| !field.option_values.contains_key(*label))
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_string();

        match field.field_type.as_str() {
            "multiselect" => {
                let mut values: Vec<Value> = option_picks
                    .iter()
                    .filter_map(|l| field.option_values.get(*l))
                    .map(|v| Value::String(value_as_string(v)))
                    .collect();
                if !custom_text.is_empty() {
                    values.push(Value::String(custom_text));
                }
                if values.is_empty()
                    && let Some(Value::Array(def)) = &field.default_value
                {
                    values = def.clone();
                }
                answer.insert(field.key.clone(), Value::Array(values));
            }
            "boolean" => {
                let val = if let Some(first) = option_picks.first() {
                    field
                        .option_values
                        .get(*first)
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                } else if let Some(Value::Bool(b)) = field.default_value {
                    b
                } else {
                    false
                };
                answer.insert(field.key.clone(), Value::Bool(val));
            }
            "number" | "integer" => {
                let raw = if !custom_text.is_empty() {
                    custom_text
                } else if let Some(first) = option_picks.first() {
                    field
                        .option_values
                        .get(*first)
                        .map(value_as_string)
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                if field.field_type == "integer" {
                    if let Ok(n) = raw.trim().parse::<i64>() {
                        answer.insert(field.key.clone(), json!(n));
                    } else if let Some(def) = &field.default_value
                        && def.is_number()
                    {
                        answer.insert(field.key.clone(), def.clone());
                    }
                } else if let Ok(f) = raw.trim().parse::<f64>()
                    && f.is_finite()
                {
                    answer.insert(field.key.clone(), json!(f));
                } else if let Some(def) = &field.default_value
                    && def.is_number()
                {
                    answer.insert(field.key.clone(), def.clone());
                }
            }
            _ => {
                if !custom_text.is_empty() {
                    answer.insert(field.key.clone(), Value::String(custom_text));
                } else if let Some(first) = option_picks.first() {
                    let s = field
                        .option_values
                        .get(*first)
                        .map(value_as_string)
                        .unwrap_or_default();
                    answer.insert(field.key.clone(), Value::String(s));
                } else if let Some(Value::String(def)) = &field.default_value {
                    answer.insert(field.key.clone(), Value::String(def.clone()));
                } else {
                    answer.insert(field.key.clone(), Value::String(String::new()));
                }
            }
        }
    }
    answer
}

// ── Shared Server State & Handlers ───────────────────────────────────────────

struct ServerInner {
    token: String,
    port: Mutex<Option<u16>>,
    test_dir: Option<PathBuf>,
    app_dir: PathBuf,
    test_override: Option<OpenCodeServerOverride>,
    active_target: Mutex<Option<OpenCodeServerTarget>>,
    pending_permissions: Mutex<HashMap<String, String>>,
    pending_forms: Mutex<HashMap<String, FormPlan>>,
}

impl ServerInner {
    fn hidden_path(&self) -> PathBuf {
        self.app_dir.join("opencode-sessions-hidden.json")
    }

    fn serve_auth_path(&self) -> PathBuf {
        self.app_dir.join("opencode-serve-auth.json")
    }

    fn read_snapshot(&self) -> crate::session_types::OpenCodeSessionsSnapshot {
        let db_path = find_open_code_db(self.test_dir.as_deref());
        read_opencode_sessions(db_path.as_deref(), &self.hidden_path(), now_ms()).unwrap_or_else(
            |_| crate::session_types::OpenCodeSessionsSnapshot {
                checked_at: now_ms(),
                ..Default::default()
            },
        )
    }

    async fn resolve_running_server(&self) -> Option<OpenCodeServerTarget> {
        if let Some(ref ov) = self.test_override {
            let base = ov.base.trim_end_matches('/').to_string();
            {
                let active = self.active_target.lock().await;
                if let Some(ref t) = *active
                    && t.base == base
                {
                    return Some(t.clone());
                }
            }
            let auth = ov.password.as_ref().map(|pw| OpenCodeAuth {
                username: ov.username.clone(),
                password: pw.clone(),
            });
            let flavor = detect_opencode_flavor(&base, auth.as_ref()).await?;
            let target = OpenCodeServerTarget { base, flavor, auth };
            *self.active_target.lock().await = Some(target.clone());
            return Some(target);
        }

        if self.test_dir.is_some() {
            return None;
        }

        if let Some(existing) = self.active_target.lock().await.clone() {
            if let Some(flavor) = detect_opencode_flavor(&existing.base, existing.auth.as_ref()).await
            {
                let updated = OpenCodeServerTarget {
                    flavor,
                    ..existing
                };
                *self.active_target.lock().await = Some(updated.clone());
                return Some(updated);
            }
            *self.active_target.lock().await = None;
        }

        let persisted = read_serve_auth(&self.serve_auth_path());
        let service_auth = read_opencode_service_auth();
        let mut attempts: Vec<(String, Option<OpenCodeAuth>)> = Vec::new();
        let mut push_attempt = |base: String, auth: Option<OpenCodeAuth>| {
            let pw = auth.as_ref().map(|a| a.password.as_str());
            if !attempts
                .iter()
                .any(|(b, a)| b == &base && a.as_ref().map(|x| x.password.as_str()) == pw)
            {
                attempts.push((base, auth));
            }
        };

        if let Some((ref auth, Some(ref url))) = service_auth
            && let Some(origin) = extract_origin(url)
        {
            push_attempt(origin.clone(), Some(auth.clone()));
            push_attempt(origin, None);
        }
        if let Some((port, ref auth)) = persisted {
            let base = format!("http://127.0.0.1:{port}");
            push_attempt(base.clone(), Some(auth.clone()));
            push_attempt(base, None);
        }
        let svc_auth_only = service_auth.map(|(a, _)| a);
        let pers_auth_only = persisted.map(|(_, a)| a);
        for port in [4096_u16, 4097_u16] {
            let base = format!("http://127.0.0.1:{port}");
            push_attempt(base.clone(), None);
            push_attempt(base.clone(), svc_auth_only.clone());
            push_attempt(base, pers_auth_only.clone());
        }

        for (base, auth) in attempts {
            if let Some(flavor) = detect_opencode_flavor(&base, auth.as_ref()).await {
                let target = OpenCodeServerTarget { base, flavor, auth };
                *self.active_target.lock().await = Some(target.clone());
                return Some(target);
            }
        }
        None
    }

    async fn list_interactions(&self) -> OpenCodeInteractions {
        let empty = OpenCodeInteractions::default();
        let Some(target) = self.resolve_running_server().await else {
            return empty;
        };
        if target.flavor == OpenCodeFlavor::V2 {
            return self.list_v2_interactions(&target).await;
        }
        let (perms_res, ques_res) = tokio::join!(
            request_opencode(
                &target,
                reqwest::Method::GET,
                "/permission",
                None,
                SEND_TIMEOUT_MS
            ),
            request_opencode(
                &target,
                reqwest::Method::GET,
                "/question",
                None,
                SEND_TIMEOUT_MS
            ),
        );
        let permissions = perms_res
            .ok()
            .and_then(|v| serde_json::from_value::<Vec<OpenCodePermissionRequest>>(v).ok())
            .unwrap_or_default();
        let questions = ques_res
            .ok()
            .and_then(|v| serde_json::from_value::<Vec<OpenCodeQuestionRequest>>(v).ok())
            .unwrap_or_default();
        OpenCodeInteractions {
            permissions,
            questions,
            ..Default::default()
        }
    }

    async fn list_v2_interactions(&self, target: &OpenCodeServerTarget) -> OpenCodeInteractions {
        let snap = self.read_snapshot();
        let now = now_ms();
        let mut candidates: Vec<_> = snap
            .sessions
            .into_iter()
            .filter(|s| s.source != Some(crate::session_types::OpenCodeSessionSource::Antigravity))
            .filter(|s| {
                matches!(
                    s.status,
                    crate::session_types::OpenCodeSessionStatus::Working
                        | crate::session_types::OpenCodeSessionStatus::Waiting
                ) || (s.status == crate::session_types::OpenCodeSessionStatus::Unknown
                    && now - s.updated_at < 15 * 60 * 1000)
            })
            .collect();
        candidates.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        candidates.truncate(24);

        let mut permissions = Vec::new();
        let mut questions = Vec::new();
        let mut next_perms = HashMap::new();
        let mut next_forms = HashMap::new();

        for session in candidates {
            let sid_enc = urlencoding::encode(&session.id);
            let perm_path = format!("/api/session/{sid_enc}/permission");
            let form_path = format!("/api/session/{sid_enc}/form");
            let (p_val, f_val) = tokio::join!(
                request_opencode(target, reqwest::Method::GET, &perm_path, None, LIST_TIMEOUT_MS),
                request_opencode(target, reqwest::Method::GET, &form_path, None, LIST_TIMEOUT_MS),
            );
            if let Ok(val) = p_val
                && let Some(data) = val.get("data").cloned()
                && let Ok(list) = serde_json::from_value::<Vec<V2Permission>>(data)
            {
                for p in list {
                    if p.id.is_empty() {
                        continue;
                    }
                    next_perms.insert(p.id.clone(), session.id.clone());
                    permissions.push(OpenCodePermissionRequest {
                        id: p.id,
                        session_id: p.session_id,
                        permission: p.action,
                        patterns: p.resources.unwrap_or_default(),
                        metadata: p.metadata,
                        always: p.save,
                        ..Default::default()
                    });
                }
            }
            if let Ok(val) = f_val
                && let Some(data) = val.get("data").cloned()
                && let Ok(list) = serde_json::from_value::<Vec<V2Form>>(data)
            {
                for f in list {
                    if f.id.is_empty() {
                        continue;
                    }
                    if let Some(plan) = form_to_question_plan(f) {
                        next_forms.insert(plan.question.id.clone(), plan.clone());
                        questions.push(plan.question);
                    }
                }
            }
        }

        *self.pending_permissions.lock().await = next_perms;
        *self.pending_forms.lock().await = next_forms;
        OpenCodeInteractions {
            permissions,
            questions,
            ..Default::default()
        }
    }

    async fn send_to_session(&self, session_id: &str, text: &str) -> Result<SendMessageResult, String> {
        let target = self
            .resolve_running_server()
            .await
            .ok_or_else(|| "OpenCode server is not running".to_string())?;
        let sid_enc = urlencoding::encode(session_id);
        match target.flavor {
            OpenCodeFlavor::V2 => {
                request_opencode(
                    &target,
                    reqwest::Method::POST,
                    &format!("/api/session/{sid_enc}/prompt"),
                    Some(json!({ "text": text, "delivery": "steer" })),
                    SEND_TIMEOUT_MS,
                )
                .await?;
            }
            OpenCodeFlavor::V1 => {
                request_opencode(
                    &target,
                    reqwest::Method::POST,
                    &format!("/session/{sid_enc}/prompt_async"),
                    Some(json!({ "parts": [{ "type": "text", "text": text }] })),
                    SEND_TIMEOUT_MS,
                )
                .await?;
            }
        }
        let live_title = self
            .read_snapshot()
            .sessions
            .into_iter()
            .find(|s| s.id == session_id)
            .map(|s| s.title)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| session_id.to_string());
        Ok(SendMessageResult {
            id: session_id.to_string(),
            title: live_title,
            created: false,
            ..Default::default()
        })
    }

    async fn reply_permission(
        &self,
        request_id: &str,
        reply: &str,
        message: Option<&str>,
    ) -> Result<(), String> {
        let target = self
            .resolve_running_server()
            .await
            .ok_or_else(|| "OpenCode server is not running".to_string())?;
        if target.flavor == OpenCodeFlavor::V2 {
            let session_id = self
                .pending_permissions
                .lock()
                .await
                .get(request_id)
                .cloned()
                .ok_or_else(|| "Permission request expired; refresh the sessions board.".to_string())?;
            let path = format!(
                "/api/session/{}/permission/{}/reply",
                urlencoding::encode(&session_id),
                urlencoding::encode(request_id)
            );
            let body = if let Some(msg) = message {
                json!({ "decision": reply, "message": msg })
            } else {
                json!({ "decision": reply })
            };
            request_opencode(&target, reqwest::Method::POST, &path, Some(body), SEND_TIMEOUT_MS).await?;
            self.pending_permissions.lock().await.remove(request_id);
            return Ok(());
        }
        let path = format!("/permission/{}/reply", urlencoding::encode(request_id));
        let body = if let Some(msg) = message {
            json!({ "reply": reply, "message": msg })
        } else {
            json!({ "reply": reply })
        };
        request_opencode(&target, reqwest::Method::POST, &path, Some(body), SEND_TIMEOUT_MS).await?;
        Ok(())
    }

    async fn reply_question(&self, request_id: &str, answers: &[Vec<String>]) -> Result<(), String> {
        let target = self
            .resolve_running_server()
            .await
            .ok_or_else(|| "OpenCode server is not running".to_string())?;
        if target.flavor == OpenCodeFlavor::V2 {
            let plan = self
                .pending_forms
                .lock()
                .await
                .get(request_id)
                .cloned()
                .ok_or_else(|| "Question expired; refresh the sessions board.".to_string())?;
            let path = format!(
                "/api/session/{}/form/{}/reply",
                urlencoding::encode(&plan.session_id),
                urlencoding::encode(request_id)
            );
            let answer = build_form_answer(&plan, answers);
            request_opencode(
                &target,
                reqwest::Method::POST,
                &path,
                Some(json!({ "answer": answer })),
                SEND_TIMEOUT_MS,
            )
            .await?;
            self.pending_forms.lock().await.remove(request_id);
            return Ok(());
        }
        let path = format!("/question/{}/reply", urlencoding::encode(request_id));
        request_opencode(
            &target,
            reqwest::Method::POST,
            &path,
            Some(json!({ "answers": answers })),
            SEND_TIMEOUT_MS,
        )
        .await?;
        Ok(())
    }
}

fn extract_origin(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let idx = trimmed.find("://")?;
    let rest = &trimmed[idx + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some(trimmed[..idx + 3 + end].to_string())
}

#[derive(Deserialize)]
struct KeyQuery {
    key: Option<String>,
}

fn is_authorized(query: &KeyQuery, headers: &HeaderMap, token: &str) -> bool {
    if query.key.as_deref() == Some(token) {
        return true;
    }
    headers
        .get(TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        == Some(token)
}

fn unauthorized_response() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        "Unauthorized: append ?key=<token> from the Sessions panel",
    )
        .into_response()
}

async fn handle_index(
    State(inner): State<Arc<ServerInner>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
) -> Response {
    if !is_authorized(&query, &headers, &inner.token) {
        return unauthorized_response();
    }
    Html(render_index_html(&current_remote_theme())).into_response()
}

async fn handle_api_sessions(
    State(inner): State<Arc<ServerInner>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
) -> Response {
    if !is_authorized(&query, &headers, &inner.token) {
        return unauthorized_response();
    }
    let snapshot = inner.read_snapshot();
    let interactions = inner.list_interactions().await;
    let mut perms_by_session: HashMap<String, Vec<OpenCodePermissionRequest>> = HashMap::new();
    for p in interactions.permissions {
        perms_by_session
            .entry(p.session_id.clone())
            .or_default()
            .push(p);
    }
    let mut ques_by_session: HashMap<String, Vec<OpenCodeQuestionRequest>> = HashMap::new();
    for q in interactions.questions {
        ques_by_session
            .entry(q.session_id.clone())
            .or_default()
            .push(q);
    }

    let sessions_json: Vec<Value> = snapshot
        .sessions
        .iter()
        .map(|s| {
            let activity_json: Vec<Value> = s
                .activity
                .iter()
                .map(|a| {
                    let mut val = serde_json::to_value(a).unwrap_or_else(|_| json!({}));
                    if let Some(obj) = val.as_object_mut() {
                        let html = if a.activity_type == OpenCodeActivityType::Text {
                            render_markdown(&a.text)
                        } else {
                            String::new()
                        };
                        let reasoning_html = a
                            .reasoning
                            .as_deref()
                            .filter(|r| !r.is_empty())
                            .map(render_markdown)
                            .unwrap_or_default();
                        obj.insert("html".to_string(), Value::String(html));
                        obj.insert("reasoningHtml".to_string(), Value::String(reasoning_html));
                    }
                    val
                })
                .collect();

            json!({
                "id": s.id,
                "title": s.title,
                "directory": s.directory,
                "model": s.model,
                "status": s.status,
                "updatedAt": s.updated_at,
                "createdAt": s.created_at,
                "source": s.source,
                "agent": s.agent,
                "parentId": s.parent_id,
                "permissions": perms_by_session.get(&s.id).cloned().unwrap_or_default(),
                "questions": ques_by_session.get(&s.id).cloned().unwrap_or_default(),
                "activity": activity_json,
            })
        })
        .collect();

    Json(json!({
        "dbPath": snapshot.db_path,
        "sessions": sessions_json,
        "hiddenCount": snapshot.hidden_count,
        "checkedAt": snapshot.checked_at,
        "theme": current_remote_theme(),
        "sendEnabled": true,
    }))
    .into_response()
}

async fn handle_api_send(
    State(inner): State<Arc<ServerInner>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !is_authorized(&query, &headers, &inner.token) {
        return unauthorized_response();
    }
    let payload: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
    let text = payload
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Empty message" })),
        )
            .into_response();
    }
    if text.chars().count() > 20_000 {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "Message too long" })),
        )
            .into_response();
    }
    let session_id = payload
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| s.chars().count() <= 256)
        .map(str::trim)
        .unwrap_or("");
    if session_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "An active session is required" })),
        )
            .into_response();
    }

    match inner.send_to_session(session_id, text).await {
        Ok(res) => Json(res).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
    }
}

async fn handle_api_interaction_reply(
    State(inner): State<Arc<ServerInner>>,
    Query(query): Query<KeyQuery>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !is_authorized(&query, &headers, &inner.token) {
        return unauthorized_response();
    }
    let payload: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
    let request_id = payload
        .get("requestId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let kind = payload
        .get("kind")
        .and_then(|v| v.as_str())
        .filter(|&k| k == "permission" || k == "question")
        .unwrap_or("");

    if request_id.is_empty() || kind.is_empty() || request_id.chars().count() > 256 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid interaction" })),
        )
            .into_response();
    }

    let result = if kind == "permission" {
        let reply = payload
            .get("reply")
            .and_then(|v| v.as_str())
            .filter(|&r| matches!(r, "once" | "always" | "reject"))
            .unwrap_or("reject");
        let message: Option<String> = payload
            .get("message")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(2000).collect());
        inner
            .reply_permission(request_id, reply, message.as_deref())
            .await
    } else {
        let answers: Vec<Vec<String>> = payload
            .get("answers")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        item.as_array()
                            .map(|sub| {
                                sub.iter()
                                    .filter_map(|x| x.as_str())
                                    .map(|s| s.chars().take(500).collect())
                                    .collect()
                            })
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default();
        inner.reply_question(request_id, &answers).await
    };

    match result {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
    }
}

fn build_router(inner: Arc<ServerInner>) -> Router {
    Router::new()
        .route("/", get(handle_index))
        .route("/api/sessions", get(handle_api_sessions))
        .route("/api/send", post(handle_api_send))
        .route("/api/interaction/reply", post(handle_api_interaction_reply))
        .fallback(get(handle_index))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(inner)
}

static REMOTE_SERVER: OnceCell<Arc<ServerInner>> = OnceCell::const_new();

fn random_hex_token() -> String {
    let bytes = *uuid::Uuid::new_v4().as_bytes();
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    )
}

async fn ensure_remote_server(state: &AppState) -> Result<(u16, String), String> {
    let settings = read_settings_json(state);
    if let Some(theme) = settings.get("theme").and_then(|v| v.as_str())
        && !theme.is_empty()
    {
        set_remote_theme(theme);
    }

    let inner = REMOTE_SERVER
        .get_or_init(|| async {
            Arc::new(ServerInner {
                token: random_hex_token(),
                port: Mutex::new(None),
                test_dir: state.test_dir.clone(),
                app_dir: state.app_dir.clone(),
                test_override: state.test_opencode_api.clone(),
                active_target: Mutex::new(None),
                pending_permissions: Mutex::new(HashMap::new()),
                pending_forms: Mutex::new(HashMap::new()),
            })
        })
        .await;

    let mut port_guard = inner.port.lock().await;
    if let Some(existing_port) = *port_guard {
        return Ok((existing_port, inner.token.clone()));
    }

    let listener = match TcpListener::bind(("0.0.0.0", REMOTE_PORT)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(("0.0.0.0", 0))
            .await
            .map_err(|e| format!("Failed to bind remote server: {e}"))?,
    };
    let actual_port = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    *port_guard = Some(actual_port);

    let router = build_router(Arc::clone(inner));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    Ok((actual_port, inner.token.clone()))
}

// ── QR & URL Formatting ──────────────────────────────────────────────────────

/// Renders a QR code as inline SVG via the `qrcode` crate.
pub fn qr_svg(text: &str, size: u32) -> Result<String, String> {
    let code =
        QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L).map_err(|e| e.to_string())?;
    let image = code
        .render::<svg::Color<'_>>()
        .min_dimensions(size, size)
        .max_dimensions(size, size)
        .quiet_zone(true)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(image)
}

/// Formats the remote sessions URL, injecting/updating the `?key=` token.
pub fn format_remote_sessions_url(
    base_url: Option<&str>,
    host: &str,
    port: u16,
    key: &str,
) -> String {
    let trimmed = base_url.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return format!("http://{host}:{port}/?key={key}");
    }
    let with_scheme = if trimmed.to_ascii_lowercase().starts_with("http://")
        || trimmed.to_ascii_lowercase().starts_with("https://")
    {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };

    if let Some(scheme_pos) = with_scheme.find("://") {
        let after_scheme = &with_scheme[scheme_pos + 3..];
        let (main_part, fragment) = match after_scheme.find('#') {
            Some(pos) => (&after_scheme[..pos], &after_scheme[pos..]),
            None => (after_scheme, ""),
        };
        let auth_end = main_part.find(['/', '?']).unwrap_or(main_part.len());
        let authority = &main_part[..auth_end];
        let rest = &main_part[auth_end..];
        if !authority.is_empty() {
            let (path, raw_query) = match rest.find('?') {
                Some(q_pos) => {
                    let p = &rest[..q_pos];
                    let q = &rest[q_pos + 1..];
                    (if p.is_empty() { "/" } else { p }, q)
                }
                None => (if rest.is_empty() { "/" } else { rest }, ""),
            };
            let mut params: Vec<String> = raw_query
                .split('&')
                .filter(|part| !part.is_empty())
                .filter(|part| {
                    let name = part.split('=').next().unwrap_or("");
                    name != "key"
                })
                .map(str::to_string)
                .collect();
            params.push(format!("key={}", urlencoding::encode(key)));
            let scheme = &with_scheme[..scheme_pos + 3];
            return format!(
                "{scheme}{authority}{path}?{}{fragment}",
                params.join("&")
            );
        }
    }

    let sep = if with_scheme.contains('?') { '&' } else { '?' };
    format!("{with_scheme}{sep}key={}", urlencoding::encode(key))
}

fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 192 && octets[1] == 168
        || octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
}

fn detect_local_lan_ipv4() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(addr) = sock.local_addr()
        && let std::net::IpAddr::V4(ip) = addr.ip()
        && is_private_lan_ipv4(ip)
    {
        return ip.to_string();
    }
    "127.0.0.1".to_string()
}

#[tauri::command]
pub async fn remote_sessions_start(
    state: tauri::State<'_, AppState>,
) -> Result<RemoteServerInfo, String> {
    let (port, key) = ensure_remote_server(&state).await?;
    Ok(RemoteServerInfo {
        port,
        key,
        ..Default::default()
    })
}

#[tauri::command]
pub async fn remote_sessions_qr(
    state: tauri::State<'_, AppState>,
    external_url: Option<String>,
) -> Result<RemoteQrInfo, String> {
    let (port, key) = ensure_remote_server(&state).await?;
    let settings = read_settings_json(&state);
    let configured_url = external_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            settings
                .get("remoteSessionsExternalUrl")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let host = detect_local_lan_ipv4();
    let final_url = format_remote_sessions_url(configured_url.as_deref(), &host, port, &key);
    let qr = qr_svg(&final_url, 148)?;
    Ok(RemoteQrInfo {
        url: final_url,
        qr,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pp-test-rem-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_format_remote_sessions_url() {
        let host = "192.168.1.50";
        let port = 4127;
        let key = "a1b2c3d4";

        assert_eq!(
            format_remote_sessions_url(None, host, port, key),
            "http://192.168.1.50:4127/?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some(""), host, port, key),
            "http://192.168.1.50:4127/?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("   "), host, port, key),
            "http://192.168.1.50:4127/?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("https://sessions.example.com"), host, port, key),
            "https://sessions.example.com/?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("http://myserver.org:8443"), host, port, key),
            "http://myserver.org:8443/?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("https://example.com/sessions/"), host, port, key),
            "https://example.com/sessions/?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("https://example.com/sessions"), host, port, key),
            "https://example.com/sessions?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("https://example.com/?tag=mobile"), host, port, key),
            "https://example.com/?tag=mobile&key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("https://example.com/?key=oldkey"), host, port, key),
            "https://example.com/?key=a1b2c3d4"
        );
        assert_eq!(
            format_remote_sessions_url(Some("example.com:4127"), host, port, key),
            "http://example.com:4127/?key=a1b2c3d4"
        );
    }

    #[test]
    fn test_qr_svg_and_themes() {
        let svg_out = qr_svg("http://192.168.1.50:4127/?key=a1b2c3d4", 148).unwrap();
        assert!(svg_out.contains("<svg"));
        assert!(svg_out.contains("</svg>"));

        let cyber = render_index_html("cyberpunk");
        assert!(cyber.contains(r#"data-theme="cyberpunk""#));
        assert!(cyber.contains("--accent: #47e9ff"));
        assert!(!cyber.contains(r#"id="promptForm""#));
        assert!(!cyber.contains("new session"));

        assert!(render_index_html("gaudy").contains(r#"data-theme="gaudy""#));
        assert!(render_index_html("light").contains(r#"data-theme="light""#));
        assert!(render_index_html("unknown-theme").contains(r#"data-theme="dark""#));
    }

    #[test]
    fn test_markdown_escaping_and_formatting() {
        let script = render_markdown("<script>alert(1)</script>");
        assert!(!script.contains("<script>"));
        assert!(script.contains("&lt;script&gt;"));

        assert_eq!(
            render_markdown("**bold** and *italic* and `code`"),
            "<p><strong>bold</strong> and <em>italic</em> and <code>code</code></p>"
        );
        assert_eq!(
            render_markdown("- a\n- b\n1. c\n2. d"),
            "<ul><li>a</li><li>b</li></ul><ol start=\"1\"><li>c</li><li>d</li></ol>"
        );
        assert_eq!(render_markdown("## Title"), "<h2>Title</h2>");
        assert_eq!(render_markdown("> quoted"), "<blockquote>quoted</blockquote>");
        assert!(render_markdown("```\nline1\nline2\n```").contains("<pre><code>line1\nline2</code></pre>"));
        assert!(render_markdown("[x](https://example.com)").contains(r#"<a href="https://example.com""#));
        assert!(render_markdown("see https://example.com/page now").contains(r#"<a href="https://example.com/page""#));
    }

    #[tokio::test]
    async fn test_axum_router_auth_sessions_and_send_validation() {
        let dir = temp_dir("router");
        let db_path = dir.join("opencode.db");
        let conn = Connection::open(&db_path).unwrap();
        let now = now_ms();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, parent_id TEXT, agent TEXT, time_created INTEGER, time_updated INTEGER, time_archived INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);",
        ).unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('s1', 'Mob Test', 'C:\\work', 'p1', 'pr-critic', ?, ?, NULL)",
            rusqlite::params![now - 2000, now],
        ).unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', 's1', ?, ?, ?)",
            rusqlite::params![now - 1000, now - 1000, json!({"role":"assistant","modelID":"m","providerID":"p"}).to_string()],
        ).unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('pt1', 'm1', 's1', ?, ?, ?)",
            rusqlite::params![now - 1000, now - 1000, json!({"type":"text","text":"### Summary\n- **done**"}).to_string()],
        ).unwrap();
        drop(conn);

        let inner = Arc::new(ServerInner {
            token: "secret12".to_string(),
            port: Mutex::new(None),
            test_dir: Some(dir.clone()),
            app_dir: dir.clone(),
            test_override: None,
            active_target: Mutex::new(None),
            pending_permissions: Mutex::new(HashMap::new()),
            pending_forms: Mutex::new(HashMap::new()),
        });
        set_remote_theme("cyberpunk");
        let app = build_router(inner);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // Unauthorized without key
        let resp = client.get(format!("{base}/api/sessions")).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 401);

        // Authorized via header on /api/sessions
        let resp = client
            .get(format!("{base}/api/sessions"))
            .header(TOKEN_HEADER, "secret12")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let json_body: Value = resp.json().await.unwrap();
        assert_eq!(json_body["theme"], "cyberpunk");
        let sess = &json_body["sessions"][0];
        assert_eq!(sess["id"], "s1");
        assert_eq!(sess["agent"], "pr-critic");
        assert_eq!(sess["parentId"], "p1");
        assert_eq!(sess["source"], "opencode");
        assert!(sess["activity"][0]["html"].as_str().unwrap().contains("<h3>Summary</h3>"));
        assert!(sess["activity"][0]["html"].as_str().unwrap().contains("<strong>done</strong>"));

        // /api/send without sessionId -> 400 active session required
        let resp = client
            .post(format!("{base}/api/send?key=secret12"))
            .json(&json!({"text": "hello"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 400);

        server_task.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}
