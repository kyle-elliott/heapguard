//! A rooted control-flow graph over dense node indices: the view that the `cfglib` solvers take
//! of the lowered bodies of the interpreter and of the MIR bodies of the walk.

/// A rooted control-flow graph over node indices below a bound, of which all or a subset are
/// nodes of the graph.
#[derive(Debug, Clone)]
pub struct DenseCfg {
    /// The bound of the node indices.
    bound: usize,
    /// The nodes of the graph, or `None` for every index below the bound.
    live: Option<Vec<usize>>,
    /// The successors of each index.
    succs: Vec<Vec<usize>>,
    /// The predecessors of each index.
    preds: Vec<Vec<usize>>,
    /// The entry node.
    root: usize,
}

impl DenseCfg {
    /// A graph of every node `0..bound`, entered at `root`, without edges.
    #[must_use]
    pub fn new(bound: usize, root: usize) -> Self {
        Self {
            bound,
            live: None,
            succs: vec![Vec::new(); bound],
            preds: vec![Vec::new(); bound],
            root,
        }
    }

    /// A graph of the nodes `live` among `0..bound`, entered at `root`, without edges.
    #[must_use]
    pub fn with_live(bound: usize, live: Vec<usize>, root: usize) -> Self {
        Self {
            live: Some(live),
            ..Self::new(bound, root)
        }
    }

    /// Adds the edge `from -> to`.
    pub fn add_edge(&mut self, from: usize, to: usize) {
        self.succs[from].push(to);
        self.preds[to].push(from);
    }
}

impl cfglib::GraphView for DenseCfg {
    type NodeId = usize;

    fn node_bound(&self) -> usize {
        self.bound
    }

    fn node_ids(&self) -> impl Iterator<Item = usize> + '_ {
        let (all, live) = match &self.live {
            Some(live) => (0..0, live.as_slice()),
            None => (0..self.bound, [].as_slice()),
        };
        all.chain(live.iter().copied())
    }

    fn successors(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        self.succs[node].iter().copied()
    }

    fn predecessors(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        self.preds[node].iter().copied()
    }
}

impl cfglib::RootedView for DenseCfg {
    fn root(&self) -> usize {
        self.root
    }
}
