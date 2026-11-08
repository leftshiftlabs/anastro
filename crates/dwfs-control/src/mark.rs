//! GC marking (§13.12 step 1): which block and node IDs live snapshots reach,
//! and from which workspaces, from ref manifests alone.
//!
//! A ref manifest is a list of reference changes relative to the parent
//! ([`crate::format::Change`]): a snapshot reaches the IDs whose count, summed
//! along its ancestry, is positive. Snapshots form a forest by `parent`; one
//! depth-first walk keeps the counts at the current snapshot, undoing each
//! snapshot's changes on the way back up. At a live snapshot only the IDs
//! that became reached since the nearest live ancestor of the same workspace
//! need marking: the rest that it still reaches, that ancestor marked
//! already. So the walk costs about the total size of the manifests.

use std::collections::{HashMap, HashSet};

use crate::ids::ObjectId;

#[derive(Debug, Clone, Default)]
pub struct Node {
    pub parent: Option<usize>,
    pub workspace: u32,
    pub live: bool,
    /// `(id, change in references)`.
    pub changes: Vec<(ObjectId, i64)>,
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
    let mut walk = Walk::default();
    // Per workspace, where in `walk.reached` its nearest live ancestor left off.
    let mut since: HashMap<u32, usize> = HashMap::new();
    let mut since_undo: Vec<(u32, Option<usize>)> = Vec::new();

    struct Frame {
        node: usize,
        undo: usize,
        reached: usize,
        since: usize,
        next_child: usize,
    }
    let mut enter = |i: usize,
                     walk: &mut Walk,
                     since: &mut HashMap<u32, usize>,
                     since_undo: &mut Vec<(u32, Option<usize>)>|
     -> Frame {
        let frame = Frame {
            node: i,
            undo: walk.undo.len(),
            reached: walk.reached.len(),
            since: since_undo.len(),
            next_child: 0,
        };
        let n = &nodes[i];
        walk.apply(&n.changes);
        if n.live {
            let start = since.get(&n.workspace).copied().unwrap_or(0);
            for id in &walk.reached[start..] {
                if walk.reaches(id) {
                    let ws = marks.entry(*id).or_default();
                    if !ws.contains(&n.workspace) {
                        ws.push(n.workspace);
                    }
                }
            }
            since_undo.push((n.workspace, since.insert(n.workspace, walk.reached.len())));
        }
        frame
    };
    let mut stack: Vec<Frame> = Vec::new();
    for root in roots {
        if !needed[root] {
            continue;
        }
        stack.push(enter(root, &mut walk, &mut since, &mut since_undo));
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
                stack.push(enter(child, &mut walk, &mut since, &mut since_undo));
                continue;
            }
            let frame = stack.pop().expect("frame");
            walk.undo_to(frame.undo, frame.reached);
            while since_undo.len() > frame.since {
                let (ws, prev) = since_undo.pop().expect("since");
                match prev {
                    Some(p) => since.insert(ws, p),
                    None => since.remove(&ws),
                };
            }
        }
    }
    marks
}

/// Reference counts at the walk's current snapshot.
#[derive(Default)]
struct Walk {
    counts: HashMap<ObjectId, i64>,
    /// `(id, count before)`, to undo on the way back up.
    undo: Vec<(ObjectId, i64)>,
    /// IDs in the order they became reached; may repeat.
    reached: Vec<ObjectId>,
}

impl Walk {
    fn apply(&mut self, changes: &[(ObjectId, i64)]) {
        for &(id, d) in changes {
            if d == 0 {
                continue;
            }
            let c = self.counts.entry(id).or_insert(0);
            let before = *c;
            self.undo.push((id, before));
            *c += d;
            if before <= 0 && *c > 0 {
                self.reached.push(id);
            }
        }
    }

    fn reaches(&self, id: &ObjectId) -> bool {
        self.counts.get(id).is_some_and(|c| *c > 0)
    }

    fn undo_to(&mut self, undo: usize, reached: usize) {
        while self.undo.len() > undo {
            let (id, before) = self.undo.pop().expect("undo");
            if before == 0 {
                self.counts.remove(&id);
            } else {
                self.counts.insert(id, before);
            }
        }
        self.reached.truncate(reached);
    }
}

/// The IDs one snapshot reaches, walking its ancestry: for checks and tests.
pub fn reach(nodes: &[Node], i: usize) -> HashSet<ObjectId> {
    let mut chain = vec![i];
    while let Some(p) = nodes[*chain.last().expect("chain")].parent {
        chain.push(p);
    }
    let mut counts: HashMap<ObjectId, i64> = HashMap::new();
    for &j in chain.iter().rev() {
        for &(id, d) in &nodes[j].changes {
            *counts.entry(id).or_default() += d;
        }
    }
    counts
        .into_iter()
        .filter(|(_, c)| *c > 0)
        .map(|(id, _)| id)
        .collect()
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
    fn removals_counts_and_forks() {
        let nodes = vec![
            // Block 4 backs two ranges.
            Node {
                changes: vec![(oid(1), 1), (oid(2), 1), (oid(4), 2)],
                ..Node::default()
            },
            Node {
                parent: Some(0),
                live: true,
                changes: vec![(oid(1), -1), (oid(3), 1), (oid(4), -1)],
                ..Node::default()
            },
            Node {
                parent: Some(0),
                workspace: 1,
                live: true,
                changes: vec![(oid(4), -2)],
            },
        ];
        let m = sorted(mark(&nodes));
        assert_eq!(
            m,
            vec![
                (oid(1), vec![1]),
                (oid(2), vec![0, 1]),
                (oid(3), vec![0]),
                (oid(4), vec![0])
            ]
        );
        assert_eq!(needed(&nodes), [true, true, true]);
    }

    fn forest() -> impl Strategy<Value = Vec<Node>> {
        let node = (
            any::<prop::sample::Index>(),
            0u32..3,
            any::<bool>(),
            prop::collection::vec((0u8..24, -2i64..=3), 0..8),
            any::<bool>(),
        );
        prop::collection::vec(node, 1..40).prop_map(|raw| {
            raw.into_iter()
                .enumerate()
                .map(|(i, (parent, workspace, live, changes, root))| Node {
                    parent: (i > 0 && !root).then(|| parent.index(i)),
                    workspace,
                    live,
                    changes: changes.into_iter().map(|(n, d)| (oid(n), d)).collect(),
                })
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
