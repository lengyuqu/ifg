use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{json, Value};

use super::super::Batch;
use super::{disposition, Decision, Own, Stage, Verdict};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Node {
    index: usize,
    stage: Stage,
}

impl Node {
    fn offset(self) -> usize {
        self.index * 2 + usize::from(self.stage == Stage::Combine)
    }
}

struct Edge<'a> {
    target: Option<Node>,
    item: Option<&'a str>,
    task_id: Option<&'a str>,
    stage: Stage,
    issue: Option<&'static str>,
}

impl Edge<'_> {
    fn report(&self, resolved: Option<&str>, verdict: Verdict) -> Value {
        json!({
            "item": self.item, "resolved_item": resolved, "task_id": self.task_id,
            "requires": self.stage.name(), "verdict": verdict.name(),
        })
    }

    fn reason(&self, code: &str, resolved: Option<&str>) -> Value {
        json!({
            "code": code, "item": self.item, "resolved_item": resolved,
            "task_id": self.task_id, "requires": self.stage.name(),
        })
    }
}

pub(super) struct Graph<'a> {
    batch: &'a Batch,
    edges: Vec<Vec<Edge<'a>>>,
}

pub(super) struct Scope {
    included: Vec<bool>,
    essential: Vec<bool>,
}
impl Scope {
    pub fn stage(&self, index: usize) -> Option<Stage> {
        if self.essential[index * 2 + 1] {
            Some(Stage::Combine)
        } else if self.essential[index * 2] {
            Some(Stage::Handoff)
        } else if self.included[index * 2 + 1] {
            Some(Stage::Combine)
        } else if self.included[index * 2] {
            Some(Stage::Handoff)
        } else {
            None
        }
    }

    pub fn required(&self, index: usize) -> bool {
        self.essential[index * 2] || self.essential[index * 2 + 1]
    }
}

#[derive(Default)]
pub(super) struct ResultItem {
    pub own: Verdict,
    pub decision: Decision,
    pub dependencies: Vec<Value>,
    pub roots: Vec<Value>,
}

struct Resolved {
    report: ResultItem,
    root_nodes: BTreeSet<Node>,
}

pub(super) struct Results(Vec<Option<Resolved>>);
impl Results {
    pub fn get(&self, index: usize, stage: Stage) -> &ResultItem {
        &self.0[Node { index, stage }.offset()]
            .as_ref()
            .expect("scoped node")
            .report
    }
}

impl<'a> Graph<'a> {
    pub fn new(batch: &'a Batch, indexes: &BTreeMap<&str, usize>, evaluations: &[Own<'a>]) -> Self {
        let mut graph = Self {
            batch,
            edges: (0..batch.items.len() * 2).map(|_| Vec::new()).collect(),
        };
        let mut tasks = BTreeMap::new();
        for (index, item) in batch.items.iter().enumerate() {
            if let Some(task_id) = item.task_id.as_deref() {
                tasks
                    .entry((item.repo.as_str(), task_id))
                    .or_insert_with(Vec::new)
                    .push(index);
            }
        }
        for (index, item) in batch.items.iter().enumerate() {
            for stage in [Stage::Handoff, Stage::Combine] {
                let node = Node { index, stage };
                let edges = &mut graph.edges[node.offset()];
                if disposition(item) == "replaced" {
                    edges.push(replaced_edge(batch, indexes, index, stage));
                }
                if disposition(item) != "active" {
                    continue;
                }
                for dependency in &item.dependencies {
                    let Some(at) = Stage::parse(&dependency.at) else {
                        edges.push(invalid_edge(
                            Some(&dependency.item),
                            stage,
                            "DEPENDENCY_STAGE_INVALID",
                        ));
                        continue;
                    };
                    if at > stage {
                        continue;
                    }
                    let Some(requires) =
                        Stage::parse(&dependency.requires).filter(|requires| *requires <= at)
                    else {
                        edges.push(invalid_edge(
                            Some(&dependency.item),
                            stage,
                            "DEPENDENCY_STAGE_INVALID",
                        ));
                        continue;
                    };
                    let target = indexes
                        .get(dependency.item.as_str())
                        .copied()
                        .map(|index| Node {
                            index,
                            stage: requires,
                        });
                    let issue = target_issue(batch, target);
                    edges.push(Edge {
                        target,
                        item: Some(&dependency.item),
                        task_id: None,
                        stage: requires,
                        issue,
                    });
                }
                for declaration in &evaluations[index].platform.declaration_edges {
                    let indexes = tasks.get(&(item.repo.as_str(), declaration.task_id));
                    let (target, issue) = match indexes.map(Vec::as_slice) {
                        Some([index]) => {
                            let target = Some(Node {
                                index: *index,
                                stage: Stage::Handoff,
                            });
                            (target, target_issue(batch, target))
                        }
                        _ => (None, Some("PLATFORM_DEPENDENCY_UNMAPPED")),
                    };
                    edges.push(Edge {
                        target,
                        item: target.map(|target| batch.items[target.index].id.as_str()),
                        task_id: Some(declaration.task_id),
                        stage: Stage::Handoff,
                        issue,
                    });
                }
            }
        }
        graph
    }

    pub fn scope(&self, requested: &BTreeSet<usize>, stage: Stage) -> Scope {
        let mut scope = Scope {
            included: vec![false; self.edges.len()],
            essential: vec![false; self.edges.len()],
        };
        let mut queue = VecDeque::new();
        for &index in requested {
            let item = &self.batch.items[index];
            let essential = item.required && matches!(disposition(item), "active" | "replaced");
            queue.push_back((Node { index, stage }, essential));
        }
        while let Some((node, essential)) = queue.pop_front() {
            let offset = node.offset();
            if scope.included[offset] && (!essential || scope.essential[offset]) {
                continue;
            }
            scope.included[offset] = true;
            scope.essential[offset] |= essential;
            if node.stage == Stage::Combine {
                queue.push_back((
                    Node {
                        stage: Stage::Handoff,
                        ..node
                    },
                    essential,
                ));
            }
            for edge in &self.edges[offset] {
                if let Some(target) = edge.target {
                    queue.push_back((target, essential));
                }
            }
        }
        scope
    }

    pub fn resolve(&self, scope: &Scope, evaluations: &[Own<'_>]) -> Results {
        let (order, cycles) = self.order(scope);
        let mut results: Vec<Option<Resolved>> = (0..self.edges.len()).map(|_| None).collect();
        for node in order {
            let item = &evaluations[node.index];
            let mut decision = item.handoff.clone();
            if node.stage == Stage::Combine {
                decision.extend(&item.combine);
            }
            let manifest_item = &self.batch.items[node.index];
            if scope.required(node.index)
                && disposition(manifest_item) == "active"
                && manifest_item.required_checks.is_empty()
            {
                decision.code(Verdict::Blocked, "CHECK_POLICY_MISSING");
            }
            let own = decision.verdict;
            let offset = node.offset();
            let mut root_nodes = BTreeSet::new();
            if own != Verdict::Ready {
                root_nodes.insert(node);
            }
            if let Some(members) = cycles.get(&node) {
                decision.add(
                    Verdict::Blocked,
                    json!({
                        "code": "DEPENDENCY_CYCLE", "item": self.item(node),
                        "members": members.iter().map(|member| json!({
                            "item": self.item(*member), "stage": member.stage.name(),
                        })).collect::<Vec<_>>(),
                    }),
                );
                root_nodes.extend(members);
            }
            let mut dependencies = Vec::new();
            for edge in &self.edges[offset] {
                let target_item = edge.target.map(|target| self.item(target));
                if let Some(issue) = edge.issue {
                    let verdict = if issue == "PLATFORM_DEPENDENCY_UNMAPPED" {
                        Verdict::Unknown
                    } else {
                        Verdict::Blocked
                    };
                    decision.add(verdict, edge.reason(issue, target_item));
                    root_nodes.insert(node);
                    dependencies.push(edge.report(target_item, verdict));
                    continue;
                }
                let Some(target) = edge.target else {
                    continue;
                };
                let evaluated = results[target.offset()].as_ref();
                // Only a cycle back edge can refer to a result that has not
                // been emitted. Its members were already recorded above.
                let verdict =
                    evaluated.map_or(Verdict::Blocked, |result| result.report.decision.verdict);
                if let Some(evaluated) = evaluated {
                    decision.incomplete |= evaluated.report.decision.incomplete;
                    root_nodes.extend(&evaluated.root_nodes);
                }
                let code = match verdict {
                    Verdict::Ready => None,
                    Verdict::Unknown => Some("DEPENDENCY_UNKNOWN"),
                    Verdict::Stale => Some("DEPENDENCY_STALE"),
                    Verdict::Blocked => Some("DEPENDENCY_BLOCKED"),
                };
                if let Some(code) = code {
                    decision.add(verdict, edge.reason(code, target_item));
                }
                dependencies.push(edge.report(target_item, verdict));
            }
            let report = ResultItem {
                own,
                decision,
                dependencies,
                roots: Vec::new(),
            };
            results[offset] = Some(Resolved { report, root_nodes });
        }
        // Back edges can connect to nodes emitted later in a cycle. Finish
        // propagating unresolved facts and root causes through those edges.
        let mut pending: VecDeque<_> = results
            .iter()
            .enumerate()
            .filter_map(|(index, resolved)| {
                resolved
                    .as_ref()
                    .filter(|resolved| {
                        resolved.report.decision.incomplete || !resolved.root_nodes.is_empty()
                    })
                    .map(|_| index)
            })
            .collect();
        let mut dependents = vec![Vec::new(); self.edges.len()];
        for (index, edges) in self
            .edges
            .iter()
            .enumerate()
            .filter(|(index, _)| scope.included[*index])
        {
            for edge in edges {
                if let Some(target) = edge.target.filter(|_| edge.issue.is_none()) {
                    dependents[target.offset()].push(index);
                }
            }
        }
        while let Some(index) = pending.pop_front() {
            let source = results[index].as_ref().expect("scoped dependency");
            let incomplete = source.report.decision.incomplete;
            let roots = source.root_nodes.clone();
            for &dependent in &dependents[index] {
                let target = results[dependent].as_mut().expect("scoped dependent");
                let became_incomplete = incomplete && !target.report.decision.incomplete;
                target.report.decision.incomplete |= incomplete;
                let prior_root_count = target.root_nodes.len();
                target.root_nodes.extend(&roots);
                if became_incomplete || target.root_nodes.len() > prior_root_count {
                    pending.push_back(dependent);
                }
            }
        }
        for resolved in results.iter_mut().flatten() {
            resolved.report.roots = resolved
                .root_nodes
                .iter()
                .map(|root| {
                    json!({
                        "item": self.item(*root), "stage": root.stage.name(),
                    })
                })
                .collect();
        }
        Results(results)
    }

    fn item(&self, node: Node) -> &str {
        &self.batch.items[node.index].id
    }

    fn order(&self, scope: &Scope) -> (Vec<Node>, BTreeMap<Node, BTreeSet<Node>>) {
        let mut state = vec![0u8; self.edges.len()];
        let mut order = Vec::new();
        let mut cycles = BTreeMap::<_, BTreeSet<_>>::new();
        for index in 0..self.batch.items.len() {
            for stage in [Stage::Handoff, Stage::Combine] {
                let root = Node { index, stage };
                if !scope.included[root.offset()] || state[root.offset()] != 0 {
                    continue;
                }
                state[root.offset()] = 1;
                let mut path = vec![(root, 0)];
                while let Some((node, step)) = path.last_mut() {
                    let node = *node;
                    let Some(edge) = self.edges[node.offset()].get(*step) else {
                        path.pop();
                        state[node.offset()] = 2;
                        order.push(node);
                        continue;
                    };
                    *step += 1;
                    let Some(target) = edge.target.filter(|_| edge.issue.is_none()) else {
                        continue;
                    };
                    match state[target.offset()] {
                        0 => {
                            state[target.offset()] = 1;
                            path.push((target, 0));
                        }
                        1 => {
                            let members: Vec<_> = path
                                .iter()
                                .map(|(node, _)| *node)
                                .skip_while(|node| *node != target)
                                .collect();
                            for member in &members {
                                cycles.entry(*member).or_default().extend(&members);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        (order, cycles)
    }
}

fn replaced_edge<'a>(
    batch: &'a Batch,
    indexes: &BTreeMap<&str, usize>,
    index: usize,
    stage: Stage,
) -> Edge<'a> {
    let item = batch.items[index].replaced_by.as_deref();
    let target = item
        .and_then(|item| indexes.get(item))
        .copied()
        .map(|index| Node { index, stage });
    Edge {
        target,
        item,
        task_id: None,
        stage,
        issue: target_issue(batch, target),
    }
}

fn target_issue(batch: &Batch, target: Option<Node>) -> Option<&'static str> {
    match target.map(|target| disposition(&batch.items[target.index])) {
        None => Some("DEPENDENCY_MISSING"),
        Some("active" | "replaced") => None,
        Some(_) => Some("DEPENDENCY_INACTIVE"),
    }
}

fn invalid_edge<'a>(item: Option<&'a str>, stage: Stage, issue: &'static str) -> Edge<'a> {
    Edge {
        target: None,
        item,
        task_id: None,
        stage,
        issue: Some(issue),
    }
}
