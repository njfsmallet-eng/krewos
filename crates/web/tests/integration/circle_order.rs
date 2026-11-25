//! Meridian circles stay in deterministic alphabetical order with no drag-and-drop reordering.

use std::io::Write;
use std::process::{Command, Stdio};

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CircleSummary, CosmosView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::styles::APP_CSS;

fn agent(id: &str, name: &str) -> AgentListItem {
    AgentListItem {
        id: id.into(),
        name: name.into(),
        title: String::new(),
        description: String::new(),
        persona: Persona::derived_from_seed(id),
    }
}

fn circle(id: &str, title: &str, members: &[&str]) -> CircleSummary {
    CircleSummary {
        id: id.into(),
        title: title.into(),
        member_ids: members.iter().map(|m| (*m).to_string()).collect(),
    }
}

fn extract_meridian_circle_ids(html: &str) -> Vec<String> {
    let list_start = html.find("data-circles-list").expect("circles list");
    let list_end = list_start + html[list_start..].find("</ul>").expect("list end");
    let list = &html[list_start..list_end];
    let mut ids = Vec::new();
    let mut cursor = list;
    let needle = "data-circle-id=\"";
    while let Some(at) = cursor.find(needle) {
        let rest = &cursor[at + needle.len()..];
        let end = rest.find('"').expect("closing quote");
        ids.push(rest[..end].to_string());
        cursor = &rest[end + 1..];
    }
    ids
}

fn tag_containing<'a>(html: &'a str, marker: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing marker `{marker}`"));
    let start = html[..at].rfind('<').expect("tag start");
    let end = at + html[at..].find('>').expect("tag end") + 1;
    &html[start..end]
}

#[test]
fn meridian_renders_circles_in_natural_case_insensitive_diacritic_folded_alphabetical_order() {
    let bootstrap = ShellBootstrap {
        view: CosmosView::Field,
        agents: vec![agent("helios", "Helios"), agent("nova", "Nova")],
        circles: vec![
            circle("c-cursor", "CursorHacked", &["helios", "nova"]),
            circle("c-kube", "Kubecost", &["helios", "nova"]),
            circle("c-java", "Java4Shell", &["helios", "nova"]),
            circle("c-nginx", "Nginx2Root", &["helios", "nova"]),
            circle("c-coder-lower", "coder", &["helios", "nova"]),
            circle("c-coder-upper", "Coder", &["helios", "nova"]),
            circle("c-lab10", "Lab10", &["helios", "nova"]),
            circle("c-lab2", "Lab2", &["helios", "nova"]),
            circle("c-lab1", "lab1", &["helios", "nova"]),
            circle("c-equipe-accent", "Équipe", &["helios", "nova"]),
            circle("c-equipe-plain", "Equipe", &["helios", "nova"]),
            circle("c-etude-nfd", "e\u{0301}tude", &["helios", "nova"]),
            circle("c-untitled", "", &["helios", "nova"]),
            circle("c-dup-b", "Alpha", &["helios", "nova"]),
            circle("c-dup-a", "Alpha", &["helios", "nova"]),
        ],
        ..Default::default()
    };

    let html = cosmos_html(&bootstrap);
    let rendered = extract_meridian_circle_ids(&html);
    assert_eq!(
        rendered,
        vec![
            "c-dup-a",
            "c-dup-b",
            "c-coder-upper",
            "c-coder-lower",
            "c-cursor",
            "c-equipe-plain",
            "c-equipe-accent",
            "c-etude-nfd",
            "c-untitled",
            "c-java",
            "c-kube",
            "c-lab1",
            "c-lab2",
            "c-lab10",
            "c-nginx",
        ],
        "Meridian must render circles in natural, case-insensitive, diacritic-folded alphabetical order with untitled circles mixed by displayed label"
    );
}

#[test]
fn meridian_links_disable_dragging_and_omit_drag_reorder_css() {
    let html = cosmos_html(&ShellBootstrap {
        circles: vec![circle("c1", "Planning", &[])],
        ..Default::default()
    });
    for marker in [
        "data-view-link=\"field\"",
        "data-circle-link",
        "data-circles-create-agent",
        "data-circles-create-circle",
    ] {
        let tag = tag_containing(&html, marker);
        assert!(
            tag.contains("draggable=\"false\""),
            "Meridian link `{marker}` must prevent native browser link dragging: {tag}"
        );
        assert!(
            !tag.contains("draggable=\"true\""),
            "Meridian link `{marker}` must not enable drag reordering: {tag}"
        );
    }

    for forbidden in [
        "cursor: grab",
        "cursor: grabbing",
        "data-dragging",
        "data-circle-drop",
        "draggable=\"true\"",
    ] {
        assert!(
            !APP_CSS.contains(forbidden),
            "CSS must not retain circle drag-and-drop styling `{forbidden}`"
        );
    }
}

#[test]
fn navigation_syncs_circle_list_without_reapplying_custom_order() {
    let navigation = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "60_constellation.js")
        .expect("navigation module")
        .1;
    let morph = navigation.find("morphCosmos(root, fresh);").expect("morph");
    assert!(
        navigation[morph..].contains("syncCirclesList();"),
        "navigation must sync circle list sizing and scroll after morphing"
    );
    assert!(
        !navigation.contains("restoreCircleOrder"),
        "navigation must not restore a legacy browser-local circle order"
    );
    assert!(
        !navigation.contains("data-dragging"),
        "constellation module must not query removed data-dragging state"
    );
}

#[test]
fn circle_list_cleans_legacy_storage_and_snaps_active_or_renamed_row() {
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
                "SKIP circle_list_cleans_legacy_storage_and_snaps_active_or_renamed_row: `node` not found ({error})"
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
  constructor(kind, id = '') {
    this.kind = kind;
    this.attrs = new Map();
    this.dataset = {};
    this.children = [];
    this.parentElement = null;
    this.hidden = false;
    this.scrollTop = 0;
    this.value = '';
    this.defaultValue = '';
    this.checked = false;
    this.defaultChecked = false;
    this.style = {
      maxHeight: '',
      removeProperty(prop) { if (prop === 'max-height') this.maxHeight = ''; },
    };
    if (id) this.attrs.set('data-circle-id', id);
  }
  getAttribute(name) { return this.attrs.get(name) ?? null; }
  setAttribute(name, value) { this.attrs.set(name, String(value)); }
  removeAttribute(name) { this.attrs.delete(name); }
  hasAttribute(name) { return this.attrs.has(name); }
  toggleAttribute(name, force) {
    const next = force === undefined ? !this.attrs.has(name) : Boolean(force);
    if (next) this.attrs.set(name, '');
    else this.attrs.delete(name);
    return next;
  }
  matches(selector) {
    return selector === `[data-circle-${this.kind}]` || (this.kind === 'list' && selector === '[data-circles-list]');
  }
  closest(selector) { return this.matches(selector) ? this : this.parentElement?.closest(selector) ?? null; }
  contains(node) {
    let cur = node;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentElement;
    }
    return false;
  }
  append(...nodes) {
    for (const node of nodes) {
      this.children.push(node);
      node.parentElement = this;
    }
  }
  getBoundingClientRect() {
    if (this.kind === 'list') return { top: 0, height: 80 };
    return { top: this.parentElement.children.indexOf(this) * 40, height: 40 };
  }
  focus() {}
}
const listeners = new Map();
const document = {
  addEventListener(name, handler) {
    const handlers = listeners.get(name) || [];
    handlers.push(handler);
    listeners.set(name, handlers);
  },
};
let storageMap = new Map([['krewos.circle-order.v1', JSON.stringify(['c', 'a', 'b'])]]);
let storageBlocked = false;
let setItemCalls = 0;
const window = {
  localStorage: {
    getItem(key) {
      if (storageBlocked) throw Error('blocked');
      return storageMap.has(key) ? storageMap.get(key) : null;
    },
    setItem(key, value) {
      if (storageBlocked) throw Error('blocked');
      setItemCalls++;
      storageMap.set(key, value);
    },
    removeItem(key) {
      if (storageBlocked) throw Error('blocked');
      storageMap.delete(key);
    },
  },
  addEventListener: document.addEventListener,
};
const sessionStorage = { getItem() { return null; }, setItem() {} };
let list;
function buildRow(id, active = false) {
  const row = new Element('row', id);
  row.setAttribute('data-circle-thread-path', `/api/threads/${id}`);
  const link = new Element('link');
  if (active) link.setAttribute('aria-current', 'page');
  const form = new Element('rename-form');
  const input = new Element('rename-input');
  input.value = 'Old';
  input.defaultValue = 'Old';
  form.append(input);
  row.append(link, form);
  return row;
}
function reset(ids, activeId = null) {
  list = new Element('list');
  for (const id of ids) list.append(buildRow(id, id === activeId));
}
function cssEscape(value) { return value; }
function $(selector, root) {
  if (selector === '[data-circles-list]') return list;
  const matchId = /^\[data-circle-row\]\[data-circle-id="([^"]+)"\]$/.exec(selector);
  if (matchId) return list.children.find(r => r.getAttribute('data-circle-id') === matchId[1]) || null;
  if (selector === '[data-circle-link][aria-current="page"]') {
    for (const r of list.children) {
      const link = r.children.find(c => c.kind === 'link' && c.getAttribute('aria-current') === 'page');
      if (link) return link;
    }
    return null;
  }
  if (selector === '[data-circle-link]') return root?.children.find(c => c.kind === 'link') || null;
  if (selector === '[data-circle-rename-form]') return root?.children.find(c => c.kind === 'rename-form') || null;
  if (selector === '[data-circle-rename-input]') {
    const form = root?.children.find(c => c.kind === 'rename-form');
    return form?.children.find(c => c.kind === 'rename-input') || null;
  }
  return null;
}
function $$(selector, root = list) {
  if (selector === '[data-circle-row]') return root.children.filter(node => node.kind === 'row');
  return [];
}
function onEvent() {}
function orreryView() { return null; }
function focusComposerMessage() { return false; }
let patchReply = { ok: true };
async function sendJson() { return patchReply; }
let nextRefresh = () => {};
async function refreshView() {
  nextRefresh();
  syncCirclesList();
}
reset(['a', 'b', 'c', 'd', 'e'], 'e');
"#;

const SCENARIOS: &str = r#"
(async () => {
  wireCircles();
  assert.equal(storageMap.has('krewos.circle-order.v1'), false, 'wireCircles must clear legacy circle-order localStorage key');
  assert.equal(setItemCalls, 0, 'wireCircles must never persist a circle order');
  for (const dragEvent of ['dragstart', 'dragover', 'drop', 'dragend', 'dragleave']) {
    assert.equal((listeners.get(dragEvent) || []).length, 0, `must not register ${dragEvent} listener`);
  }
  // List has height 80 (2 visible rows of 40px); active row 'e' is at index 4 -> scrollTop snaps to (4 - 2 + 1) * 40 = 120.
  assert.equal(list.scrollTop, 120, 'initial load snaps active circle row into view');

  // Blocked storage must not break startup.
  storageBlocked = true;
  wireCircles();
  storageBlocked = false;

  // Renaming inactive row 'e' while 'd' is active moves 'e' to index 0 ('Alpha') after server refresh.
  reset(['a', 'b', 'c', 'd', 'e'], 'd');
  syncCirclesList();
  assert.equal(list.scrollTop, 80, 'active row d (index 3) sits in view at scrollTop 80');
  const rowE = list.children.find(r => r.getAttribute('data-circle-id') === 'e');
  const inputE = $('[data-circle-rename-input]', rowE);
  inputE.value = 'Alpha';
  nextRefresh = () => {
    reset(['e', 'a', 'b', 'c', 'd'], 'd');
    list.scrollTop = 120;
  };
  await submitCircleRename(rowE);
  assert.equal(list.scrollTop, 0, 'renaming an inactive circle scrolls to reveal its new alphabetical slot');

  // Subsequent normal navigation resumes snapping to the active circle ('d' at index 4 -> scrollTop 120).
  syncCirclesList();
  assert.equal(list.scrollTop, 120, 'subsequent sync returns to snapping active circle row');

  console.log('Alphabetical circle list: legacy cleanup, no-drag, and rename-scroll checks passed.');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;
