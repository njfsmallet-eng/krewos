//! Drag-and-drop ordering runs against the served script with a hermetic DOM/storage fixture.

use std::io::Write;
use std::process::{Command, Stdio};

use krewos_web::bootstrap::{CircleSummary, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::shell_progressive::SHELL_JS_MODULES;

#[test]
fn circle_links_expose_dragging_without_making_edit_controls_draggable() {
    let html = cosmos_html(&ShellBootstrap {
        circles: vec![CircleSummary {
            id: "c1".into(),
            title: "Planning".into(),
            member_ids: Vec::new(),
        }],
        ..Default::default()
    });
    let marker = html.find("data-circle-link").expect("circle link");
    let start = html[..marker].rfind("<a").expect("link tag");
    let end = marker + html[marker..].find('>').expect("tag end");
    let link = &html[start..end];
    assert!(link.contains("draggable=\"true\""), "{link}");
    assert!(!link.contains("Drag to reorder"), "{link}");
}

#[test]
fn navigation_reapplies_the_browser_circle_order() {
    let navigation = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "60_constellation.js")
        .expect("navigation module")
        .1;
    let morph = navigation.find("morphCosmos(root, fresh);").expect("morph");
    assert!(navigation[morph..].contains("restoreCircleOrder();"));
}

#[test]
fn circle_order_drag_drop_and_storage_contract() {
    let source = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "90_circles.js")
        .expect("circles module")
        .1;
    let child = Command::new("node")
        .arg("--input-type=commonjs")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "SKIP circle_order_drag_drop_and_storage_contract: `node` not found ({error})"
            );
            return;
        }
        Err(error) => panic!("Node.js is required to verify the browser contract: {error}"),
    };
    let script = format!("{FIXTURE}\n{source}\n{SCENARIOS}");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write fixture");
    let output = child.wait_with_output().expect("contract output");
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

const FIXTURE: &str = r#"
const assert = require('node:assert/strict');
class Element {
  constructor(kind, id = '') { this.kind = kind; this.attrs = new Map(); this.children = []; this.parentElement = null; if (id) this.attrs.set('data-circle-id', id); }
  getAttribute(name) { return this.attrs.get(name) ?? null; }
  setAttribute(name, value) { this.attrs.set(name, value); }
  removeAttribute(name) { this.attrs.delete(name); }
  matches(selector) { return selector === `[data-circle-${this.kind}]` || (this.kind === 'list' && selector === '[data-circles-list]'); }
  closest(selector) { return this.matches(selector) ? this : this.parentElement?.closest(selector) ?? null; }
  append(...nodes) { for (const node of nodes) this.insertBefore(node, null); }
  insertBefore(node, next) {
    if (node === next) return;
    if (node.parentElement) node.parentElement.children.splice(node.parentElement.children.indexOf(node), 1);
    const index = next ? this.children.indexOf(next) : this.children.length;
    this.children.splice(index, 0, node); node.parentElement = this;
  }
  get nextElementSibling() { return this.parentElement?.children[this.parentElement.children.indexOf(this) + 1] ?? null; }
  getBoundingClientRect() { return { top: this.parentElement.children.indexOf(this) * 40, height: 40 }; }
}
const listeners = new Map();
const document = { addEventListener(name, handler) { const handlers = listeners.get(name) || []; handlers.push(handler); listeners.set(name, handlers); } };
let stored = JSON.stringify(['c', 'a', 'b']);
let blocked = false;
let writes = 0;
const window = {
  localStorage: { getItem() { if (blocked) throw Error('blocked'); return stored; }, setItem(key, value) { if (blocked) throw Error('blocked'); stored = value; writes++; } },
  addEventListener: document.addEventListener,
};
let list;
function reset(ids) {
  list = new Element('list');
  for (const id of ids) { const row = new Element('row', id); row.append(new Element('link')); list.append(row); }
}
function $(selector, root) {
  if (selector === '[data-circles-list]') return list;
  return $$(selector, root)[0] || null;
}
function $$(selector, root = list) {
  if (selector === '[data-circle-row]') return root.children.filter(node => node.kind === 'row');
  if (selector === '[data-circle-drop]') return list.children.filter(node => node.attrs.has('data-circle-drop'));
  if (selector === '[data-circle-link]') return root.children.filter(node => node.kind === 'link');
  if (selector === '[data-circle-rename-form]:not([hidden])') return root.renaming ? [{}] : [];
  return [];
}
function onEvent() {}
function emit(name, target, extra = {}) {
  const event = { target, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, ...extra };
  for (const handler of listeners.get(name) || []) handler(event);
  return event;
}
const ids = () => list.children.map(row => row.getAttribute('data-circle-id'));
const row = id => list.children.find(row => row.getAttribute('data-circle-id') === id);
const link = id => row(id).children[0];
function start(id) {
  const dataTransfer = { effectAllowed: '', dropEffect: '', setData(type, value) { this.type = type; this.value = value; } };
  emit('dragstart', link(id), { dataTransfer });
  assert.equal(dataTransfer.effectAllowed, 'move');
  return dataTransfer;
}
reset(['a', 'b', 'c']);
"#;

const SCENARIOS: &str = r#"
wireCircles();
assert.deepEqual(ids(), ['c', 'a', 'b'], 'saved order restored at startup');
let transfer = start('b');
assert.equal(row('b').getAttribute('data-dragging'), '');
let event = emit('dragover', link('c'), { clientY: 1, dataTransfer: transfer });
assert.equal(event.defaultPrevented, true);
assert.equal(row('c').getAttribute('data-circle-drop'), 'before');
assert.deepEqual(ids(), ['c', 'a', 'b'], 'hover only previews');
emit('drop', link('c'), { clientY: 1, dataTransfer: transfer });
assert.deepEqual(ids(), ['b', 'c', 'a']);
assert.deepEqual(JSON.parse(stored), ids());
assert.equal(row('b').getAttribute('data-dragging'), null);
assert.equal(row('c').getAttribute('data-circle-drop'), null);
transfer = start('b');
emit('dragover', link('a'), { clientY: 119, dataTransfer: transfer });
assert.equal(row('a').getAttribute('data-circle-drop'), 'after');
emit('drop', link('a'), { clientY: 119, dataTransfer: transfer });
assert.deepEqual(ids(), ['c', 'a', 'b'], 'move to last position');
const beforeCancel = writes;
transfer = start('c');
emit('dragover', link('b'), { clientY: 119, dataTransfer: transfer });
emit('dragend', link('c'));
assert.deepEqual(ids(), ['c', 'a', 'b'], 'cancel keeps order');
assert.equal(writes, beforeCancel);
assert.equal(row('b').getAttribute('data-circle-drop'), null);
event = emit('dragover', link('a'), { clientY: 45, dataTransfer: transfer });
assert.equal(event.defaultPrevented, false, 'external drag ignored');
emit('drop', link('a'), { clientY: 45, dataTransfer: transfer });
assert.equal(writes, beforeCancel);
row('a').renaming = true;
emit('dragstart', link('a'), { dataTransfer: transfer });
assert.equal(row('a').getAttribute('data-dragging'), null, 'rename cannot drag');
row('a').renaming = false;
const button = new Element('delete'); row('a').append(button);
emit('dragstart', button, { dataTransfer: transfer });
assert.equal(row('a').getAttribute('data-dragging'), null, 'buttons cannot drag');
reset(['a', 'b', 'd']);
restoreCircleOrder();
assert.deepEqual(ids(), ['a', 'b', 'd'], 'deleted IDs ignored, new circles appended');
reset(['a', 'b', 'c', 'd']);
restoreCircleOrder();
assert.deepEqual(ids(), ['c', 'a', 'b', 'd'], 'fragment refresh retains order');
emit('storage', null, { key: CIRCLE_ORDER_KEY, newValue: JSON.stringify(['b', 'c', 'a']) });
assert.deepEqual(ids(), ['b', 'c', 'a', 'd'], 'other tabs follow ordering');
for (const invalid of ['broken json', '{}', '[1,"a"]']) {
  emit('storage', null, { key: CIRCLE_ORDER_KEY, newValue: invalid });
  assert.deepEqual(ids(), ['b', 'c', 'a', 'd'], 'invalid storage is harmless');
}
blocked = true;
transfer = start('d');
emit('drop', link('b'), { clientY: 1, dataTransfer: transfer });
assert.deepEqual(ids(), ['d', 'b', 'c', 'a'], 'blocked storage still allows reorder');
reset(['a', 'b', 'c', 'd']);
restoreCircleOrder();
assert.deepEqual(ids(), ['d', 'b', 'c', 'a'], 'in-memory fallback survives refresh');
console.log('Circle ordering: drag/drop, cancellation, refresh and storage checks passed.');
"#;
