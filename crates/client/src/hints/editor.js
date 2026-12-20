
const $=id=>document.getElementById(id);
const paths=['M5 5h14v11H5z M9 20h6 M12 16v4 M8 10l3 3 5-5','M14 6a5 5 0 0 0-6 6L3 17a3 3 0 0 0 4 4l5-5a5 5 0 0 0 6-6l-3 3-4-4z','M9 3h6 M10 3v6L4 19q-1 2 2 2h12q3 0 2-2L14 9V3 M8 14h8','M3 19V6l5 5 4-4 4 4 5-5v13z M3 19h18','M4 5h16v14H4z M4 10h16 M9 10v9','M4 7h15m-4-4 4 4-4 4 M20 17H5m4-4-4 4 4 4','M5 4h14v14H5z M9 8h6 M9 12h4 M9 18v3l4-3','M13 2 5 14h6l-1 8 9-12h-7z'];
const icon=n=>'<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="'+paths[n]+'"/></svg>';
const token = location.hash.slice(1) || sessionStorage.getItem('editor');
if (token) sessionStorage.setItem('editor',token);
history.replaceState(null, '', '/');
const drafts = new Map();
let items, item, doc, tab = 0, pending = 0, generation = 0, timer;
const role = () => item.id.startsWith('role/');
const esc = value => String(value).replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;');
const changed = () => doc && doc.text !== doc.draft;

async function request(action, params = {}) {
  const response = await fetch('/hints', {
    method:'POST', credentials:'omit', redirect:'error',
    headers:{'Authorization':'Bearer ' + token,'Content-Type':'application/json'},
    body:JSON.stringify({action,...params})
  });
  if (response.status === 403) throw Error('Open the link printed by substate hints edit.');
  const result = await response.json();
  if (!response.ok) throw Error(result.error);
  return result;
}
function notice(message, error = false) {
  $('notice').textContent = message;
  $('notice').className = error ? 'wrong' : '';
}
function menu() {
  $('menu').replaceChildren();
  for (const [prefix, label] of [['role/', 'Roles'], ['event/', 'Events']]) {
    const title = document.createElement('div');
    title.className = 'eyebrow';
    title.textContent = label;
    $('menu').append(title);
    for (const entry of items.filter(r => r.id.startsWith(prefix))) {
      const button = document.createElement('button');
      const cached = drafts.get(entry.id);
      if (entry === item) button.className = 'on';
      const symbols = { reviewer:0,fixer:1,'smoke-tester':2,'ci-failed':3,overlap:4,landed:5,report:6 };
      button.innerHTML = icon(symbols[entry.id.split('/')[1]] ?? 7);
      button.append(document.createTextNode(entry.label));
      if (cached?.text !== cached?.draft) button.insertAdjacentHTML('beforeend','<span class="badge draft">Draft</span>');
      else if (entry.template) button.insertAdjacentHTML('beforeend','<span class="badge demo">New</span>');
      button.onclick = () => select(entry);
      $('menu').append(button);
    }
  }
}

async function select(entry) {
  const current = ++generation;
  pending++;
  clearTimeout(timer);
  notice('');
  item = entry;
  doc = null;
  menu();
  $('main').hidden = $('preview').hidden = true;
  try {
    const loaded = drafts.get(entry.id) || await request('open',{id:entry.id});
    if (generation !== current) return;
    doc = loaded;
    doc.draft ??= doc.text;
    drafts.set(entry.id,doc);
    $('title').textContent = item.label;
    $('path').textContent = doc.path;
    $('main').hidden = $('preview').hidden = false;
    $('example').innerHTML = '<option>Example 1</option><option>Example 2</option>';
    $('example').onchange = preview;
    $('syslabel').textContent = role() ? 'Assignment controls' : 'Delivery details';
    $('system').textContent = role() ?
      'The client supplies the assignment token, revision and expiry separately. Renew before reporting. Complete or release the claim when finished.' :
      'Routing and wake facts are supplied by Substate. If the full line exceeds 240 characters, the client uses the built-in guidance.';
    $('tag').textContent = role() ? 'Role' : 'Event';
    $('subject').textContent = item.label;
    $('facts').textContent = doc.trigger;
    show(0);
  } catch (e) {
    if (current === generation) notice(entry.label + ' · ' + e.message,true);
  }
}

function show(next) {
  tab = next;
  const panel = $('panel');
  $('tabs').replaceChildren();
  for (const [i, title] of ['Instructions','YAML','History'].entries()) {
    const button = document.createElement('button');
    button.textContent = title;
    if (tab === i) button.className = 'on';
    button.onclick = () => show(i);
    $('tabs').append(button);
  }
  if (!tab) {
    panel.innerHTML = '<h3 class="field">When</h3><div class="trigger">' + icon(7) + esc(doc.trigger) +
      '</div><div class="space field"><h3><label for="editor">What should the agent do?</label></h3></div>' +
      '<div class="edit"><textarea spellcheck="false" id="editor"></textarea>' +
      '<div class="row toolbar"><small>Insert</small>' +
      doc.fields.map(k => '<button class="chip">{{' + esc(k) + '}}</button>').join('') +
      '</div></div><div class="wrong note" id="error" role="alert"></div>' +
      '<div class="action"><button class="plain" id="default">Use default</button>' +
      '<button id="undo">Discard</button><button id="save" class="primary" disabled>Review changes</button></div>';
    const editor = $('editor');
    editor.value = doc.draft;
    editor.oninput = () => {
      doc.draft = editor.value;
      notice('');
      pending++;
      $('save').disabled = true;
      clearTimeout(timer);
      timer = setTimeout(preview,140);
    };
    document.querySelectorAll('.chip').forEach(button => button.onclick = () => {
      editor.setRangeText(button.textContent,editor.selectionStart,editor.selectionEnd,'end');
      editor.focus();
      editor.oninput();
    });
    $('default').hidden = doc.default == null;
    $('default').onclick = () => restore(doc.default);
    $('undo').onclick = () => restore(doc.text);
    $('save').onclick = review;
  } else if (tab === 1) {
    panel.innerHTML = '<h3 class="field">Repository file</h3><pre id="yaml" class="diff"></pre>' +
      '<small>Change instructions here or edit the YAML in your checkout. To change the trigger, edit the role file and rejoin.</small>';
  } else {
    panel.innerHTML = '<p class="note">Loading Git history…</p>';
    versions(generation);
  }
  preview();
}
function restore(text) {
  doc.draft = text;
  show(0);
}
async function versions(current) {
  try {
    const rows = await request('history',{id:item.id});
    if (generation !== current || tab !== 2) return;
    $('panel').innerHTML = '<p class="note">Up to 12 recent commits for this file. Restoring changes only the instruction draft.</p>';
    if (!rows.length) $('panel').insertAdjacentHTML('beforeend','<p class="field">No committed instructions yet.</p>');
    for (const row of rows) {
      const card = document.createElement('div');
      card.className = 'history';
      card.innerHTML = '<div class="space"><code>' + esc(row.hash.slice(0,9)) + '</code><small>' + esc(row.date) +
        '</small></div><p>' + esc(row.text) + '</p><button>Restore as draft</button>';
      card.querySelector('button').onclick = () => restore(row.text);
      $('panel').append(card);
    }
  } catch (e) { if (current === generation) notice(e.message,true); }
}

const edit = () => ({id:item.id,original:doc.original,text:doc.draft});
async function preview() {
  clearTimeout(timer);
  const current = ++pending;
  const dirty = changed();
  const custom = doc.original !== null && doc.default !== doc.text;
  $('kind').className = 'badge ' + (dirty ? 'draft' : custom ? 'custom' : '');
  $('kind').textContent = dirty ? 'Draft' : item.template ? 'Template' : custom ? 'Customized' : 'Default';
  $('live').textContent = dirty ? 'Draft' : 'Sample';
  menu();
  if (!tab) {
    $('save').disabled = true;
    $('undo').disabled = !dirty;
    $('default').disabled = doc.draft === doc.default;
  }
  try {
    const result = await request('preview',{...edit(),sample:$('example').selectedIndex === 1});
    if (current !== pending) return;
    $('output').textContent = result.preview;
    if (tab === 1) $('yaml').textContent = dirty ? result.yaml : doc.yaml;
    if (!tab) {
      $('error').textContent = '';
      $('save').disabled = !dirty && !item.template;
    }
  } catch(e) {
    if (current !== pending) return;
    $('output').textContent = 'Preview unavailable. ' + e.message;
    if (!tab) $('error').textContent = e.message;
    if (tab === 1) $('yaml').textContent = doc.yaml;
  }
}

function review() {
  const modal = $('modal');
  modal.innerHTML = '<h2>Review instructions</h2><p><code>' + esc(doc.path) +
    '</code></p><p class="muted">Save to this checkout only. Instructions already delivered are unchanged.</p>' +
    '<h3 class="field">Current</h3><pre class="old">' + esc(item.template ? 'No file yet' : doc.text) +
    '</pre><h3>Proposed</h3><pre>' + esc(doc.draft) + '</pre><p id="failure" class="wrong"></p>' +
    '<div class="action"><button id="cancel">Keep editing</button><button class="primary" id="apply">Save to worktree</button></div>';
  $('cancel').onclick = () => modal.close();
  $('apply').onclick = async () => {
    $('apply').disabled = $('cancel').disabled = true;
    modal.oncancel = e => e.preventDefault();
    try {
      const updated = await request('save',edit());
      item.template = false;
      drafts.set(item.id,updated);
      modal.close();
      await select(item);
      notice('Saved ' + updated.path + ' locally. Review the file in Git before committing.');
    } catch (e) {
      $('failure').textContent = e.message;
      $('apply').disabled = $('cancel').disabled = false;
    } finally { modal.oncancel = null; }
  };
  modal.showModal();
}

async function load() {
  try {
    const data = await request('list');
    items = data.items;
    $('repo').textContent = data.repo;
    $('branch').textContent = data.branch || 'No commits';
    drafts.clear();
    await select(items.find(r => r.id === item?.id) || items[0]);
  } catch (e) { notice(e.message,true); }
}
const unsaved = () => [...drafts.values()].some(d => d.text !== d.draft);
$('reload').onclick = () => { if (!unsaved() || confirm('Discard all unsaved drafts?')) load(); };
addEventListener('beforeunload', e => { if (unsaved()) {e.preventDefault(); e.returnValue = true;} });
load();
