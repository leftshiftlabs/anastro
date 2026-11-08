//! GC marking (§13.12 step 1): which block and node IDs live snapshots reach,
//! and from which workspaces, from ref manifests alone.
//!
//! A snapshot reaches its parent's IDs, less its manifest's `removed`, plus
//! its `added`. Snapshots form a forest by `parent`; one depth-first walk
//! keeps the set the current snapshot reaches, undoing each snapshot's
//! changes on the way back up. At a live snapshot only the IDs added since
//! the nearest live ancestor of the same workspace need marking: the rest
//! that it still reaches, that ancestor marked already. So the walk costs
//! about the total size of the manifests.

use std::collections::{HashMap, HashSet};

use crate::ids::ObjectId;

#[derive(Debug, Clone, Default)]
pub struct Node {
    pub parent: Option<usize>,
    pub workspace: u32,
    pub live: bool,
    pub added: Vec<ObjectId>,
    pub removed: Vec<ObjectId>,
}

/// Each reached ID, with the workspaces whose live snapshots reach it.
pub type Marks = HashMap<ObjectId, Vec<u32>>;

/// Which nodes GC must keep: live ones and their ancestors, whose manifests
/// the live ones are relative to.
pub fn needed(nodes: &[Node]) -> Vec<bool> {
    let mut needed = vec![false; nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        if !n.live {
            continue;
        }
        let mut at = Some(i);
        while let Some(j) = at {
            if needed[j] {
                break;
            }
            needed[j] = true;
            at = nodes[j].parent;
        }
    }
    needed
}

enum Undo {
    Reinsert(ObjectId),
    Remove(ObjectId),
}

pub fn mark(nodes: &[Node]) -> Marks {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut roots = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        match n.parent {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    let needed = needed(nodes);

    let mut marks = Marks::new();
    let mut current: HashSet<ObjectId> = HashSet::new();
    let mut undo: Vec<Undo> = Vec::new();
    let mut added: Vec<ObjectId> = Vec::new();
    // Per workspace, where in `added` its nearest live ancestor left off.
    let mut since: HashMap<u32, usize> = HashMap::new();
    let mut since_undo: Vec<(u32, Option<usize>)> = Vec::new();

    struct Frame {
        node: usize,
        undo: usize,
        added: usize,
        since: usize,
        next_child: usize,
    }
    let mut stack: Vec<Frame> = Vec::new();
    for root in roots {
        if !needed[root] {
            continue;
        }
        stack.push(enter(
            root,
            nodes,
            &mut current,
            &mut undo,
            &mut added,
            &mut since,
            &mut since_undo,
            &mut marks,
        ));
        while let Some(top) = stack.last_mut() {
            let kids = &children[top.node];
            let mut next = None;
            while let Some(&c) = kids.get(top.next_child) {
                top.next_child += 1;
                if needed[c] {
                    next = Some(c);
                    break;
                }
            }
            if let Some(child) = next {
                stack.push(enter(
                    child,
                    nodes,
                    &mut current,
                    &mut undo,
                    &mut added,
                    &mut since,
                    &mut since_undo,
                    &mut marks,
                ));
                continue;
            }
            let frame = stack.pop().expect("frame");
            while undo.len() > frame.undo {
                match undo.pop().expect("undo") {
                    Undo::Reinsert(id) => {
                        current.insert(id);
                    }
                    Undo::Remove(id) => {
                        current.remove(&id);
                    }
                }
            }
            added.truncate(frame.added);
            while since_undo.len() > frame.since {
                let (ws, prev) = since_undo.pop().expect("since");
                match prev {
                    Some(p) => since.insert(ws, p),
                    None => since.remove(&ws),
                };
            }
        }
    }
    return marks;

    #[allow(clippy::too_many_arguments)]
    fn enter(
        i: usize,
        nodes: &[Node],
        current: &mut HashSet<ObjectId>,
        undo: &mut Vec<Undo>,
        added: &mut Vec<ObjectId>,
        since: &mut HashMap<u32, usize>,
        since_undo: &mut Vec<(u32, Option<usize>)>,
        marks: &mut Marks,
    ) -> Frame {
        let frame = Frame {
            node: i,
            undo: undo.len(),
            added: added.len(),
            since: since_undo.len(),
            next_child: 0,
        };
        let n = &nodes[i];
        for id in &n.removed {
            if current.remove(id) {
                undo.push(Undo::Reinsert(*id));
            }
        }
        for id in &n.added {
            if current.insert(*id) {
                undo.push(Undo::Remove(*id));
                added.push(*id);
            }
        }
        if n.live {
            let start = since.get(&n.workspace).copied().unwrap_or(0);
            for id in &added[start..] {
                if current.contains(id) {
                    let ws = marks.entry(*id).or_default();
                    if !ws.contains(&n.workspace) {
                        ws.push(n.workspace);
                    }
                }
            }
            since_undo.push((n.workspace, since.insert(n.workspace, added.len())));
        }
        frame
    }
}

/// The IDs one snapshot reaches, walking its ancestry: for checks and tests.
pub fn reach(nodes: &[Node], i: usize) -> HashSet<ObjectId> {
    let mut chain = vec![i];
    while let Some(p) = nodes[*chain.last().expect("chain")].parent {
        chain.push(p);
    }
    let mut set = HashSet::new();
    for &j in chain.iter().rev() {
        for id in &nodes[j].removed {
            set.remove(id);
        }
        set.extend(nodes[j].added.iter().copied());
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn oid(n: u8) -> ObjectId {
        ObjectId([n; 32])
    }

    /// The definition: every live snapshot's reach, attributed to its workspace.
    fn naive(nodes: &[Node]) -> Marks {
        let mut marks = Marks::new();
        for (i, n) in nodes.iter().enumerate().filter(|(_, n)| n.live) {
            for id in reach(nodes, i) {
                let ws = marks.entry(id).or_default();
                if !ws.contains(&n.workspace) {
                    ws.push(n.workspace);
                }
            }
        }
        marks
    }

    fn sorted(mut m: Marks) -> Vec<(ObjectId, Vec<u32>)> {
        for v in m.values_mut() {
            v.sort();
        }
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort();
        v
    }

    #[test]
    fn removals_and_forks() {
        let nodes = vec![
            Node {
                added: vec![oid(1), oid(2)],
                ..Node::default()
            },
            Node {
                parent: Some(0),
                live: true,
                removed: vec![oid(1)],
                added: vec![oid(3)],
                ..Node::default()
            },
            Node {
                parent: Some(0),
                workspace: 1,
                live: true,
                ..Node::default()
            },
        ];
        let m = sorted(mark(&nodes));
        assert_eq!(
            m,
            vec![(oid(1), vec![1]), (oid(2), vec![0, 1]), (oid(3), vec![0])]
        );
        assert_eq!(needed(&nodes), [true, true, true]);
    }

    fn forest() -> impl Strategy<Value = Vec<Node>> {
        let node = (
            any::<prop::sample::Index>(),
            0u32..3,
            any::<bool>(),
            prop::collection::vec(0u8..24, 0..6),
            prop::collection::vec(0u8..24, 0..4),
            any::<bool>(),
        );
        prop::collection::vec(node, 1..40).prop_map(|raw| {
            raw.into_iter()
                .enumerate()
                .map(
                    |(i, (parent, workspace, live, added, removed, root))| Node {
                        parent: (i > 0 && !root).then(|| parent.index(i)),
                        workspace,
                        live,
                        added: added.into_iter().map(oid).collect(),
                        removed: removed.into_iter().map(oid).collect(),
                    },
                )
                .collect()
        })
    }

    proptest! {
        /// The incremental walk marks exactly what live snapshots reach.
        #[test]
        fn mark_matches_definition(nodes in forest()) {
            prop_assert_eq!(sorted(mark(&nodes)), sorted(naive(&nodes)));
        }
    }
}
