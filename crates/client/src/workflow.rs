//! A local workflow graph. Adapters resolve names within a source and emit
//! links in the direction of propagation, from upstream to downstream.
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const MAX_SOURCES: usize = 64;
const MAX_NODES: usize = 4096;
const MAX_LINKS: usize = 16_384;

/// Nodes and links from one source, before qualification.
#[derive(Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Fragment {
    pub nodes: Vec<String>,
    pub links: Vec<Link>,
}

/// A directed relationship between two node names.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub struct Link {
    pub from: String,
    pub to: String,
    #[serde(flatten)]
    pub relation: Relation,
}

/// Why the downstream node is connected.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(tag = "kind", content = "output", rename_all = "lowercase")]
pub enum Relation {
    Output(String),
    Needs,
    Invokes,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
struct Node {
    id: String,
    adapter: String,
    path: String,
    name: String,
}

/// A versioned, deterministic snapshot with IDs of the form `adapter/path#name`.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub struct Graph {
    version: u8,
    nodes: BTreeSet<Node>,
    edges: BTreeSet<Link>,
    #[serde(skip)]
    sources: BTreeSet<(String, String)>,
}

impl Default for Graph {
    fn default() -> Self {
        Self {
            version: 1,
            nodes: BTreeSet::new(),
            edges: BTreeSet::new(),
            sources: BTreeSet::new(),
        }
    }
}

fn token(text: &str, limit: usize, punctuation: &[u8]) -> bool {
    !matches!(text, "" | "." | "..")
        && text.len() <= limit
        && text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || punctuation.contains(&c))
}

fn name_ok(name: &str) -> bool {
    token(name, 128, b":@.-_")
}

fn source_ok(adapter: &str, path: &str) -> bool {
    token(adapter, 32, b".-_")
        && path.len() <= 256
        && path.split('/').all(|part| token(part, 256, b"@.-_"))
}

/// Build the ID used by an accepted fragment. Graph mutations validate
/// all components and references independently of this formatter.
pub fn id(adapter: &str, path: &str, name: &str) -> String {
    format!("{adapter}/{path}#{name}")
}

/// Recover the source and local name from a well-formed qualified ID.
pub fn split_id(id: &str) -> Option<(&str, &str, &str)> {
    let (adapter, rest) = id.split_once('/')?;
    let (path, name) = rest.split_once('#')?;
    (source_ok(adapter, path) && name_ok(name)).then_some((adapter, path, name))
}

fn validate(relation: &Relation) -> Result<(), &'static str> {
    if matches!(relation, Relation::Output(output) if !name_ok(output)) {
        return Err("invalid workflow output");
    }
    Ok(())
}

impl Graph {
    /// Add one source atomically. Exact duplicate links collapse, while
    /// distinct relations between the same endpoints remain visible.
    ///
    /// # Errors
    /// Rejects unsafe identifiers, repeated sources or nodes, missing
    /// endpoints, cycles and graphs over the size limits.
    pub fn add(
        &mut self,
        adapter: &str,
        path: &str,
        fragment: Fragment,
    ) -> Result<(), &'static str> {
        if self.sources.len() == MAX_SOURCES
            || fragment.nodes.len() > MAX_NODES - self.nodes.len()
            || fragment.links.len() > MAX_LINKS
        {
            return Err("workflow graph too large");
        }
        if !source_ok(adapter, path) {
            return Err("invalid workflow source");
        }
        let source = (adapter.to_owned(), path.to_owned());
        if self.sources.contains(&source) {
            return Err("duplicate workflow source");
        }

        let mut names = BTreeSet::new();
        for name in &fragment.nodes {
            if !name_ok(name) || !names.insert(name.as_str()) {
                return Err("invalid or duplicate workflow node");
            }
        }
        let mut links = BTreeSet::new();
        for link in fragment.links {
            if !names.contains(link.from.as_str()) || !names.contains(link.to.as_str()) {
                return Err("missing workflow node");
            }
            validate(&link.relation)?;
            links.insert(link);
        }
        if links.len() > MAX_LINKS - self.edges.len() {
            return Err("workflow graph too large");
        }
        // Every endpoint belongs to this new source. A cycle cannot cross
        // into a previously accepted fragment.
        check_cycles(names, &links)?;

        let qualify = |name: &str| id(adapter, path, name);
        self.sources.insert(source);
        self.nodes
            .extend(fragment.nodes.into_iter().map(|name| Node {
                id: qualify(&name),
                adapter: adapter.to_owned(),
                path: path.to_owned(),
                name,
            }));
        self.edges.extend(links.into_iter().map(|link| Link {
            from: qualify(&link.from),
            to: qualify(&link.to),
            relation: link.relation,
        }));
        Ok(())
    }

    /// Link two registered IDs, including nodes from different sources.
    ///
    /// # Errors
    /// Rejects missing nodes, invalid output names, cycles and excess edges.
    pub fn connect(
        &mut self,
        from: &str,
        to: &str,
        relation: Relation,
    ) -> Result<(), &'static str> {
        validate(&relation)?;
        if !self.nodes.iter().any(|node| node.id == from)
            || !self.nodes.iter().any(|node| node.id == to)
        {
            return Err("missing workflow node");
        }
        let edge = Link {
            from: from.to_owned(),
            to: to.to_owned(),
            relation,
        };
        if self.edges.contains(&edge) {
            return Ok(());
        }
        if self.edges.len() == MAX_LINKS {
            return Err("workflow graph too large");
        }
        if from == to || self.downstream(to).is_some_and(|ids| ids.contains(&from)) {
            return Err("cyclic workflow");
        }
        self.edges.insert(edge);
        Ok(())
    }

    /// Qualified node IDs, including those with no links.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.nodes.iter().map(|node| node.id.as_str())
    }

    /// Qualified links in the same order as the serialized edges.
    pub fn links(&self) -> impl Iterator<Item = (&str, &str, &Relation)> {
        self.edges
            .iter()
            .map(|edge| (edge.from.as_str(), edge.to.as_str(), &edge.relation))
    }

    /// All transitive upstream IDs in lexical order, or None for an unknown ID.
    pub fn upstream(&self, id: &str) -> Option<Vec<&str>> {
        self.reachable(id, true)
    }

    /// All transitive downstream IDs in lexical order, or None for an unknown ID.
    pub fn downstream(&self, id: &str) -> Option<Vec<&str>> {
        self.reachable(id, false)
    }

    fn reachable(&self, id: &str, reverse: bool) -> Option<Vec<&str>> {
        let start = self.nodes.iter().find(|node| node.id == id)?;
        let mut adjacent = BTreeMap::<_, Vec<_>>::new();
        for link in &self.edges {
            let (a, b) = (link.from.as_str(), link.to.as_str());
            let (from, to) = if reverse { (b, a) } else { (a, b) };
            adjacent.entry(from).or_default().push(to);
        }
        let mut pending = vec![start.id.as_str()];
        let mut seen = BTreeSet::new();
        while let Some(node) = pending.pop() {
            for next in adjacent.remove(node).unwrap_or_default() {
                if seen.insert(next) {
                    pending.push(next);
                }
            }
        }
        Some(seen.into_iter().collect())
    }
}

// Iterative removal keeps stack usage independent of workflow depth.
fn check_cycles<'a>(
    names: BTreeSet<&'a str>,
    links: &'a BTreeSet<Link>,
) -> Result<(), &'static str> {
    let mut incoming = BTreeMap::new();
    let mut outgoing = BTreeMap::<_, Vec<_>>::new();
    for link in links {
        *incoming.entry(link.to.as_str()).or_insert(0usize) += 1;
        outgoing
            .entry(link.from.as_str())
            .or_default()
            .push(link.to.as_str());
    }
    let mut ready: Vec<_> = names
        .into_iter()
        .filter(|name| !incoming.contains_key(name))
        .collect();
    while let Some(node) = ready.pop() {
        for child in outgoing.remove(node).unwrap_or_default() {
            let count = incoming.get_mut(child).ok_or("missing workflow node")?;
            *count -= 1;
            if *count == 0 {
                ready.push(child);
            }
        }
    }
    if outgoing.is_empty() {
        Ok(())
    } else {
        Err("cyclic workflow")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn qualified_ids_round_trip_without_ambiguous_separators() {
        let path = ".github/workflows/ci.yml";
        let name = "test:@lib.unit-x_1";
        let qualified = id("actions", path, name);
        assert_eq!(split_id(&qualified), Some(("actions", path, name)));
        assert_eq!(split_id("actions/ci.yml#job#extra"), None);
        assert_eq!(split_id("actions/../ci.yml#job"), None);
    }

    fn link(from: &str, to: &str, relation: Relation) -> Link {
        Link {
            from: from.into(),
            to: to.into(),
            relation,
        }
    }

    fn fragment() -> Fragment {
        let needs = link("build", "ci:test", Relation::Needs);
        Fragment {
            nodes: vec!["ci:test".into(), "build".into()],
            links: vec![needs.clone(), needs],
        }
    }

    fn graph(sources: impl IntoIterator<Item = (&'static str, &'static str, Fragment)>) -> Graph {
        let mut graph = Graph::default();
        for (adapter, path, fragment) in sources {
            graph.add(adapter, path, fragment).unwrap();
        }
        graph
    }

    /// Linked by an output as well.
    fn twice() -> Fragment {
        let mut source = fragment();
        let output = Relation::Output("url".into());
        source.links.push(link("build", "ci:test", output));
        source
    }

    #[test]
    fn json_keeps_distinct_relations_and_one_of_each() {
        let (a, b) = ("npm/package.json#build", "npm/package.json#ci:test");
        let expected = json!({
            "version": 1,
            "nodes": [
                {"id": a, "adapter": "npm", "path": "package.json", "name": "build"},
                {"id": b, "adapter": "npm", "path": "package.json", "name": "ci:test"}
            ],
            "edges": [
                {"from": a, "to": b, "kind": "output", "output": "url"},
                {"from": a, "to": b, "kind": "needs"}
            ]
        });
        let graph = graph([("npm", "package.json", twice())]);
        assert_eq!(serde_json::to_value(graph).unwrap(), expected);
    }

    #[test]
    fn the_order_of_a_source_changes_nothing() {
        let mut reversed = twice();
        reversed.nodes.reverse();
        reversed.links.reverse();
        let [one, other] =
            [twice(), reversed].map(|source| graph([("npm", "package.json", source)]));
        assert_eq!(one, other);
    }

    const BUILD: &str = "actions/.github/workflows/ci.yml#build";
    const TEST: &str = "actions/.github/workflows/ci.yml#ci:test";
    const NPM_BUILD: &str = "npm/package.json#build";
    const NPM_TEST: &str = "npm/package.json#ci:test";

    /// The workflow's test runs the package's build.
    fn joined() -> Graph {
        let mut graph = graph([
            ("actions", ".github/workflows/ci.yml", fragment()),
            ("npm", "package.json", fragment()),
        ]);
        for _ in 0..2 {
            graph.connect(TEST, NPM_BUILD, Relation::Invokes).unwrap();
        }
        graph
    }

    #[test]
    fn a_source_alone_reaches_only_its_own() {
        let graph = graph([
            ("actions", ".github/workflows/ci.yml", fragment()),
            ("npm", "package.json", fragment()),
        ]);
        assert_eq!(graph.downstream(BUILD), Some(vec![TEST]));
        assert_eq!(graph.downstream("unknown"), None);
    }

    #[test]
    fn paths_across_sources_are_transitive() {
        let graph = joined();
        assert_eq!(graph.links().count(), 3);
        assert_eq!(
            graph.downstream(BUILD),
            Some(vec![TEST, NPM_BUILD, NPM_TEST])
        );
        assert_eq!(graph.upstream(NPM_TEST), Some(vec![BUILD, TEST, NPM_BUILD]));
        assert_eq!(graph.upstream(BUILD), Some(vec![]));
    }

    #[test]
    fn a_cycle_or_an_unknown_node_connects_nothing() {
        for (from, to) in [(NPM_TEST, BUILD), (BUILD, "missing")] {
            let mut graph = joined();
            assert!(graph.connect(from, to, Relation::Needs).is_err());
            assert_eq!(graph, joined());
        }
    }

    /// Refused, and nothing of it kept.
    fn refused(path: &str, source: Fragment) -> bool {
        let before = graph([("a", "ci.yml", fragment())]);
        let mut after = before.clone();
        after.add("a", path, source).is_err() && after == before
    }

    #[test]
    fn a_source_is_refused_for_its_path() {
        for path in [
            "ci.yml",
            "",
            "/tmp/file",
            "a//b",
            "../ci",
            "a/./b",
            "x#y",
            "x\ny",
        ] {
            assert!(refused(path, fragment()), "{path}");
        }
    }

    #[test]
    fn a_source_with_a_cycle_or_a_dangling_link_is_refused() {
        let (mut cycle, mut dangling) = (fragment(), fragment());
        let back = link("ci:test", "build", Relation::Invokes);
        cycle.links.push(back);
        dangling.nodes.pop();
        assert!(refused("next", cycle));
        assert!(refused("next", dangling));
    }

    #[test]
    fn a_source_is_refused_for_a_name() {
        for name in ["", "..", "node#id", "unsafe\n", "build", &"a".repeat(129)] {
            let mut source = fragment();
            source.nodes.push(name.to_owned());
            assert!(refused("next", source), "{name}");
        }
    }

    #[test]
    fn deep_chains_are_bounded_and_iterative() {
        let mut graph = Graph::default();
        let mut source = Fragment::default();
        for index in 0..MAX_NODES {
            source.nodes.push(index.to_string());
            if index > 0 {
                source.links.push(Link {
                    from: (index - 1).to_string(),
                    to: index.to_string(),
                    relation: Relation::Needs,
                });
            }
        }
        graph.add("a", "chain", source).unwrap();
        assert_eq!(graph.downstream("a/chain#0").unwrap().len(), MAX_NODES - 1);
        assert!(graph.add("b", "chain", fragment()).is_err());
    }
}
