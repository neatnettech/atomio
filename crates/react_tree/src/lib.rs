//! React component tree model for atomio.
//!
//! Holds a flat node table keyed by an opaque `NodeId`, plus a roots vector
//! and per-node child lists, so updates can mutate sub-trees without
//! re-allocating the world. Pure model -- no I/O.
//!
//! ### Wire format note
//!
//! React DevTools backend emits incremental "operations" arrays
//! (mount/unmount/update/reorder) over its own protocol. We don't decode
//! those bytes here -- the bridge layer will translate them into the
//! semantic methods on [`ComponentTree`] (`mount`, `unmount`,
//! `set_props`, `set_state`, `reorder_children`). That keeps this crate
//! testable with hand-written fixtures and lets the protocol decoder
//! evolve independently.
//!
//! For early integration, [`ComponentTree::seed_from_devtools_snapshot`]
//! accepts a generic JSON shape: an array of `{ id, name, props?, state?,
//! children? }` objects, recursive, with no parent pointers. Useful for
//! seeding the UI from a one-shot dump before incremental ops are wired.

use serde_json::Value;
use std::collections::HashMap;

/// Maximum characters of preview text the component-detail panel
/// renders before appending `...`. Sized so a one-line preview fits
/// the typical 600-700px dock width at the pane's text size.
const MAX_PREVIEW_LEN: usize = 120;

/// Format a `Value` (props / state) as a single-line preview for the
/// component-detail panel. Keeps top-level keys / elements visible
/// (truncated to the first three plus `...`), collapses nested objects
/// to `{...}` and nested arrays to `[N]`. Returns `"{}"` / `"[]"` for
/// empty containers.
///
/// Pure formatting. Not used internally by the model, but lives here
/// rather than in the UI crate because the rules are about React
/// component data shape, not gpui rendering.
pub fn format_value_short(value: &Value) -> String {
    let s = render_top(value);
    if s.chars().count() <= MAX_PREVIEW_LEN {
        s
    } else {
        let head: String = s.chars().take(MAX_PREVIEW_LEN).collect();
        format!("{head}...")
    }
}

fn render_top(v: &Value) -> String {
    match v {
        Value::String(s) => render_string(s),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(a) => render_array(a),
        Value::Object(o) => render_object_top(o),
    }
}

fn render_object_top(o: &serde_json::Map<String, Value>) -> String {
    if o.is_empty() {
        return "{}".into();
    }
    // Sort keys so the preview is deterministic. `serde_json::Map` is a
    // sorted `BTreeMap` by default but becomes an insertion-ordered
    // `IndexMap` whenever the `preserve_order` feature is in the build --
    // which it is for the full workspace, since gpui pulls serde_json in
    // with that feature and Cargo unifies it across every crate. Sorting
    // here keeps the output identical regardless, and alphabetical is what
    // Chrome DevTools shows.
    let mut keys: Vec<&String> = o.keys().collect();
    keys.sort();
    let mut items: Vec<String> = keys
        .iter()
        .take(3)
        .map(|k| format!("{k}: {}", render_short(&o[*k])))
        .collect();
    if o.len() > 3 {
        items.push("...".into());
    }
    format!("{{{}}}", items.join(", "))
}

fn render_array(a: &[Value]) -> String {
    if a.is_empty() {
        return "[]".into();
    }
    let mut items: Vec<String> = a.iter().take(3).map(render_short).collect();
    if a.len() > 3 {
        items.push("...".into());
    }
    format!("[{}]", items.join(", "))
}

/// Render `v` as a one-token summary. Used for *nested* values inside
/// an object or array preview so we don't recurse arbitrarily.
fn render_short(v: &Value) -> String {
    match v {
        Value::String(s) => render_string(s),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(a) => {
            if a.is_empty() {
                "[]".into()
            } else {
                format!("[{}]", a.len())
            }
        }
        Value::Object(o) => {
            if o.is_empty() {
                "{}".into()
            } else {
                "{...}".into()
            }
        }
    }
}

fn render_string(s: &str) -> String {
    // Flatten newlines / tabs so the single-line preview stays single
    // line. We don't truncate here -- the top-level cap handles that
    // and gives a more useful "..." position for long flat strings.
    let flattened: String = s
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            c => c,
        })
        .collect();
    format!("\"{flattened}\"")
}

/// Opaque node identifier. Allocated by the protocol decoder; the model
/// just stores them. Strings rather than ints because React DevTools uses
/// stringy ids and Hermes' fusebox bridge mirrors that.
pub type NodeId = String;

/// One component instance in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub id: NodeId,
    /// Display name -- typically the component or HTML/native tag (e.g.
    /// `View`, `Text`, `App`, `MyButton`).
    pub name: String,
    /// Optional element key.
    pub key: Option<String>,
    /// Props as raw JSON. UI lazy-renders by drilling in.
    pub props: Value,
    /// Local state as raw JSON. Empty object when none.
    pub state: Value,
    /// Children in render order.
    pub children: Vec<NodeId>,
    /// Parent id, if any. Roots have `None`.
    pub parent: Option<NodeId>,
}

impl Component {
    /// Convenience: create a node with empty props/state and no children.
    pub fn leaf(id: impl Into<NodeId>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            key: None,
            props: Value::Object(Default::default()),
            state: Value::Object(Default::default()),
            children: Vec::new(),
            parent: None,
        }
    }
}

/// Component tree: flat node table + roots list.
#[derive(Debug, Default, Clone)]
pub struct ComponentTree {
    nodes: HashMap<NodeId, Component>,
    roots: Vec<NodeId>,
}

impl ComponentTree {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace a node. Re-parents under `parent` (or root).
    /// Doesn't auto-add to parent's children -- callers (or
    /// [`ComponentTree::mount`]) handle that.
    pub fn upsert(&mut self, node: Component) {
        let id = node.id.clone();
        let parent = node.parent.clone();
        self.nodes.insert(id.clone(), node);
        if parent.is_none() && !self.roots.contains(&id) {
            self.roots.push(id);
        }
    }

    /// Mount a new node at the end of `parent`'s children. When `parent`
    /// is `None`, the node becomes a root.
    pub fn mount(&mut self, mut node: Component, parent: Option<NodeId>) {
        let id = node.id.clone();
        node.parent = parent.clone();
        self.nodes.insert(id.clone(), node);
        match parent {
            Some(pid) => {
                if let Some(p) = self.nodes.get_mut(&pid) {
                    if !p.children.contains(&id) {
                        p.children.push(id);
                    }
                }
            }
            None => {
                if !self.roots.contains(&id) {
                    self.roots.push(id);
                }
            }
        }
    }

    /// Remove a node and the entire sub-tree rooted at it.
    pub fn unmount(&mut self, id: &str) {
        // Detach from parent / roots first.
        let parent = self.nodes.get(id).and_then(|n| n.parent.clone());
        if let Some(pid) = &parent {
            if let Some(p) = self.nodes.get_mut(pid) {
                p.children.retain(|c| c != id);
            }
        } else {
            self.roots.retain(|r| r != id);
        }
        // Recursively drop sub-tree.
        let mut stack = vec![id.to_string()];
        while let Some(cur) = stack.pop() {
            if let Some(node) = self.nodes.remove(&cur) {
                stack.extend(node.children);
            }
        }
    }

    /// Replace the props of an existing node. No-op if missing.
    pub fn set_props(&mut self, id: &str, props: Value) {
        if let Some(n) = self.nodes.get_mut(id) {
            n.props = props;
        }
    }

    /// Replace the state of an existing node. No-op if missing.
    pub fn set_state(&mut self, id: &str, state: Value) {
        if let Some(n) = self.nodes.get_mut(id) {
            n.state = state;
        }
    }

    /// Reorder children of a node. Children not present in `order` are
    /// silently dropped from the list. Callers should pass a complete order.
    pub fn reorder_children(&mut self, id: &str, order: Vec<NodeId>) {
        if let Some(n) = self.nodes.get_mut(id) {
            n.children = order;
        }
    }

    pub fn get(&self, id: &str) -> Option<&Component> {
        self.nodes.get(id)
    }

    pub fn roots(&self) -> &[NodeId] {
        &self.roots
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Drop everything. Used on disconnect.
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.roots.clear();
    }

    /// Produce a depth-first list of `(id, depth)` for rendering. Caller
    /// gets ordered ids ready to map onto rows.
    pub fn flatten(&self) -> Vec<(NodeId, u32)> {
        let mut out = Vec::with_capacity(self.nodes.len());
        for r in &self.roots {
            self.walk(r, 0, &mut out);
        }
        out
    }

    /// Filtered depth-first list. Empty / whitespace `query` returns the
    /// full tree. A non-empty query is matched case-insensitively against
    /// each node's `name`. For every matching node, the node itself, all
    /// of its ancestors, and its entire subtree stay visible -- ancestors
    /// for context, subtree because filtering by a parent is also a
    /// reasonable "drill into this group" intent.
    pub fn flatten_filtered(&self, query: &str) -> Vec<(NodeId, u32)> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.flatten();
        }
        let needle = trimmed.to_lowercase();
        let mut visible: std::collections::HashSet<NodeId> = std::collections::HashSet::new();
        for (id, node) in &self.nodes {
            if !node.name.to_lowercase().contains(&needle) {
                continue;
            }
            // Ancestors -- climb until we hit a node we've already
            // recorded (cycle guard for malformed trees + early exit
            // when another match already populated this chain).
            let mut cur = node.parent.clone();
            while let Some(p) = cur {
                if !visible.insert(p.clone()) {
                    break;
                }
                cur = self.nodes.get(&p).and_then(|n| n.parent.clone());
            }
            // Self + entire subtree.
            let mut stack = vec![id.clone()];
            while let Some(cur) = stack.pop() {
                if !visible.insert(cur.clone()) {
                    continue;
                }
                if let Some(n) = self.nodes.get(&cur) {
                    stack.extend(n.children.iter().cloned());
                }
            }
        }
        let mut out = Vec::new();
        for r in &self.roots {
            self.walk_filtered(r, 0, &visible, &mut out);
        }
        out
    }

    /// Number of nodes whose name matches `query`. Distinct from
    /// `flatten_filtered(...).len()` -- that includes ancestor rows kept
    /// for context. This counts only direct matches, which is what the
    /// pane header chip should display ("7 of 123 components").
    pub fn count_filtered(&self, query: &str) -> usize {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.len();
        }
        let needle = trimmed.to_lowercase();
        self.nodes
            .values()
            .filter(|c| c.name.to_lowercase().contains(&needle))
            .count()
    }

    fn walk_filtered(
        &self,
        id: &str,
        depth: u32,
        visible: &std::collections::HashSet<NodeId>,
        out: &mut Vec<(NodeId, u32)>,
    ) {
        if !visible.contains(id) {
            return;
        }
        if let Some(node) = self.nodes.get(id) {
            out.push((node.id.clone(), depth));
            for c in &node.children {
                self.walk_filtered(c, depth + 1, visible, out);
            }
        }
    }

    fn walk(&self, id: &str, depth: u32, out: &mut Vec<(NodeId, u32)>) {
        if let Some(node) = self.nodes.get(id) {
            out.push((node.id.clone(), depth));
            for c in &node.children {
                self.walk(c, depth + 1, out);
            }
        }
    }

    /// Seed the tree from a one-shot devtools-style snapshot. Each entry
    /// is `{ id, name, key?, props?, state?, children? }` with `children`
    /// recursive. Wipes existing state.
    pub fn seed_from_devtools_snapshot(&mut self, snapshot: &Value) {
        self.clear();
        if let Some(arr) = snapshot.as_array() {
            for entry in arr {
                self.seed_one(entry, None);
            }
        }
    }

    fn seed_one(&mut self, value: &Value, parent: Option<NodeId>) {
        let Some(obj) = value.as_object() else {
            return;
        };
        let Some(id) = obj.get("id").and_then(|v| v.as_str()) else {
            return;
        };
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown")
            .to_string();
        let key = obj
            .get("key")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let props = obj
            .get("props")
            .cloned()
            .unwrap_or(Value::Object(Default::default()));
        let state = obj
            .get("state")
            .cloned()
            .unwrap_or(Value::Object(Default::default()));
        let node = Component {
            id: id.to_string(),
            name,
            key,
            props,
            state,
            children: Vec::new(),
            parent: parent.clone(),
        };
        self.mount(node, parent.clone());
        if let Some(arr) = obj.get("children").and_then(|v| v.as_array()) {
            for child in arr {
                self.seed_one(child, Some(id.to_string()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_creates_root_then_child() {
        let mut t = ComponentTree::new();
        t.mount(Component::leaf("1", "App"), None);
        t.mount(Component::leaf("2", "View"), Some("1".into()));
        assert_eq!(t.roots(), &["1".to_string()]);
        assert_eq!(t.get("1").unwrap().children, vec!["2".to_string()]);
        assert_eq!(t.get("2").unwrap().parent.as_deref(), Some("1"));
    }

    #[test]
    fn unmount_drops_subtree() {
        let mut t = ComponentTree::new();
        t.mount(Component::leaf("1", "App"), None);
        t.mount(Component::leaf("2", "View"), Some("1".into()));
        t.mount(Component::leaf("3", "Text"), Some("2".into()));
        t.unmount("2");
        assert_eq!(t.len(), 1);
        assert!(t.get("2").is_none());
        assert!(t.get("3").is_none());
        assert!(t.get("1").unwrap().children.is_empty());
    }

    #[test]
    fn set_props_and_state() {
        let mut t = ComponentTree::new();
        t.mount(Component::leaf("1", "App"), None);
        t.set_props("1", serde_json::json!({"title": "hi"}));
        t.set_state("1", serde_json::json!({"count": 3}));
        let n = t.get("1").unwrap();
        assert_eq!(n.props["title"], "hi");
        assert_eq!(n.state["count"], 3);
    }

    #[test]
    fn reorder_children_swaps() {
        let mut t = ComponentTree::new();
        t.mount(Component::leaf("1", "App"), None);
        t.mount(Component::leaf("a", "A"), Some("1".into()));
        t.mount(Component::leaf("b", "B"), Some("1".into()));
        t.reorder_children("1", vec!["b".into(), "a".into()]);
        assert_eq!(
            t.get("1").unwrap().children,
            vec!["b".to_string(), "a".to_string()]
        );
    }

    #[test]
    fn flatten_dfs_order() {
        let mut t = ComponentTree::new();
        t.mount(Component::leaf("1", "App"), None);
        t.mount(Component::leaf("a", "A"), Some("1".into()));
        t.mount(Component::leaf("a1", "A1"), Some("a".into()));
        t.mount(Component::leaf("b", "B"), Some("1".into()));
        let flat = t.flatten();
        let ids: Vec<_> = flat.iter().map(|(i, _)| i.clone()).collect();
        assert_eq!(ids, vec!["1", "a", "a1", "b"]);
        let depths: Vec<_> = flat.iter().map(|(_, d)| *d).collect();
        assert_eq!(depths, vec![0, 1, 2, 1]);
    }

    fn sample_tree() -> ComponentTree {
        // App
        //   Screen
        //     Header
        //     CheckoutButton
        //   Footer
        //     Button
        let mut t = ComponentTree::new();
        t.mount(Component::leaf("1", "App"), None);
        t.mount(Component::leaf("2", "Screen"), Some("1".into()));
        t.mount(Component::leaf("3", "Header"), Some("2".into()));
        t.mount(Component::leaf("4", "CheckoutButton"), Some("2".into()));
        t.mount(Component::leaf("5", "Footer"), Some("1".into()));
        t.mount(Component::leaf("6", "Button"), Some("5".into()));
        t
    }

    #[test]
    fn flatten_filtered_empty_query_returns_full_tree() {
        let t = sample_tree();
        assert_eq!(t.flatten_filtered("").len(), t.flatten().len());
        assert_eq!(t.flatten_filtered("   ").len(), t.flatten().len());
    }

    #[test]
    fn flatten_filtered_keeps_ancestors_of_matches() {
        let t = sample_tree();
        // "button" matches CheckoutButton (id 4) AND Button (id 6).
        // Each match drags its ancestor chain along.
        let rows = t.flatten_filtered("button");
        let ids: Vec<_> = rows.iter().map(|(i, _)| i.clone()).collect();
        assert_eq!(ids, vec!["1", "2", "4", "5", "6"]);
        // Depths come from the original tree, not the filtered position.
        let depths: Vec<_> = rows.iter().map(|(_, d)| *d).collect();
        assert_eq!(depths, vec![0, 1, 2, 1, 2]);
    }

    #[test]
    fn flatten_filtered_case_insensitive() {
        let t = sample_tree();
        // Casing of query and name shouldn't matter.
        let ids: Vec<_> = t
            .flatten_filtered("CHECKOUT")
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        assert_eq!(ids, vec!["1", "2", "4"]);
        let ids: Vec<_> = t
            .flatten_filtered("screen")
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        assert_eq!(ids, vec!["1", "2", "3", "4"]);
    }

    #[test]
    fn flatten_filtered_no_match_returns_empty() {
        let t = sample_tree();
        assert!(t.flatten_filtered("ghosts").is_empty());
    }

    #[test]
    fn count_filtered_counts_only_direct_matches() {
        let t = sample_tree();
        // "button" matches CheckoutButton + Button = 2; ancestors don't
        // contribute to the count even though they show up in the rows.
        assert_eq!(t.count_filtered("button"), 2);
        // Empty query falls back to total node count.
        assert_eq!(t.count_filtered(""), t.len());
    }

    #[test]
    fn flatten_filtered_matching_root_keeps_subtree() {
        // When a parent matches, its entire subtree stays visible --
        // filtering by a parent is "drill into this group" rather than
        // "isolate just this node".
        let t = sample_tree();
        let ids: Vec<_> = t
            .flatten_filtered("App")
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        assert_eq!(ids, vec!["1", "2", "3", "4", "5", "6"]);
    }

    #[test]
    fn format_value_short_primitives() {
        assert_eq!(format_value_short(&serde_json::json!("hi")), "\"hi\"");
        assert_eq!(format_value_short(&serde_json::json!(42)), "42");
        assert_eq!(format_value_short(&serde_json::json!(3.5)), "3.5");
        assert_eq!(format_value_short(&serde_json::json!(true)), "true");
        assert_eq!(format_value_short(&serde_json::json!(null)), "null");
    }

    #[test]
    fn format_value_short_empty_containers() {
        assert_eq!(format_value_short(&serde_json::json!({})), "{}");
        assert_eq!(format_value_short(&serde_json::json!([])), "[]");
    }

    #[test]
    fn format_value_short_top_object_keeps_keys() {
        // Keys are sorted alphabetically for a deterministic preview,
        // which is also what Chrome DevTools shows.
        let v = serde_json::json!({"title": "Hello", "count": 3, "enabled": true});
        assert_eq!(
            format_value_short(&v),
            "{count: 3, enabled: true, title: \"Hello\"}"
        );
    }

    #[test]
    fn format_value_short_top_array_keeps_elements() {
        let v = serde_json::json!([1, 2, 3]);
        assert_eq!(format_value_short(&v), "[1, 2, 3]");
    }

    #[test]
    fn format_value_short_object_with_overflow_keys() {
        let v = serde_json::json!({"a": 1, "b": 2, "c": 3, "d": 4});
        // Keys are sorted, so the first three are a/b/c and the fourth
        // is replaced by "...".
        assert_eq!(format_value_short(&v), "{a: 1, b: 2, c: 3, ...}");
    }

    #[test]
    fn format_value_short_array_with_overflow_elements() {
        let v = serde_json::json!([10, 20, 30, 40, 50]);
        assert_eq!(format_value_short(&v), "[10, 20, 30, ...]");
    }

    #[test]
    fn format_value_short_collapses_nested_objects() {
        // Nested objects render as `{...}` (non-empty) or `{}` (empty)
        // to keep the preview a single readable line. Top-level keys
        // come out alphabetical (sorted by the formatter).
        let v = serde_json::json!({"style": {"flex": 1}, "blank": {}, "title": "x"});
        assert_eq!(
            format_value_short(&v),
            "{blank: {}, style: {...}, title: \"x\"}"
        );
    }

    #[test]
    fn format_value_short_collapses_nested_arrays_with_length() {
        let v = serde_json::json!({"items": [1, 2, 3, 4], "blank": [], "tags": ["a"]});
        assert_eq!(format_value_short(&v), "{blank: [], items: [4], tags: [1]}");
    }

    #[test]
    fn format_value_short_flattens_multiline_strings() {
        let v = serde_json::json!({"msg": "line1\nline2\tend"});
        assert_eq!(format_value_short(&v), "{msg: \"line1 line2 end\"}");
    }

    #[test]
    fn format_value_short_truncates_long_output() {
        let big_string = "x".repeat(300);
        let v = serde_json::json!({"big": big_string});
        let out = format_value_short(&v);
        assert!(out.ends_with("..."));
        // Cap is 120 chars plus the "..." marker.
        assert_eq!(out.chars().count(), 120 + 3);
    }

    #[test]
    fn seed_from_snapshot() {
        let snap = serde_json::json!([
            {
                "id": "1",
                "name": "App",
                "props": {"x": 1},
                "children": [
                    {"id": "2", "name": "View", "children": [
                        {"id": "3", "name": "Text"}
                    ]}
                ]
            }
        ]);
        let mut t = ComponentTree::new();
        t.seed_from_devtools_snapshot(&snap);
        assert_eq!(t.len(), 3);
        assert_eq!(t.flatten().len(), 3);
        assert_eq!(t.get("1").unwrap().props["x"], 1);
        assert_eq!(t.get("3").unwrap().parent.as_deref(), Some("2"));
    }

    #[test]
    fn clear_empties() {
        let mut t = ComponentTree::new();
        t.mount(Component::leaf("1", "App"), None);
        t.clear();
        assert!(t.is_empty());
        assert!(t.roots().is_empty());
    }
}
