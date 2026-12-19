//! The corpus: the pinned crates of `corpus.toml`, the layout of the directory that holds their
//! sources and the runs, and the pool of workers that fetches, analyzes and compares them.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

/// The pinned crate list.
const CORPUS: &str = include_str!("../corpus.toml");

/// The crates that a task works on at once by default: the analyses of a run, the downloads before
/// it, the comparisons of two runs. The largest crate of the corpus takes about 4.4 GB at its peak
/// under HeapGuard 0.2.1 and nine of ten take under 0.5 GB, so four analyses stay within 20 GB.
pub(crate) const DEFAULT_JOBS: NonZeroUsize = NonZeroUsize::new(4).unwrap();

/// A crate of the corpus.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CorpusCrate {
    /// The package name on crates.io.
    pub(crate) name: String,
    /// The pinned version.
    pub(crate) version: String,
    /// Analyze it with `--all-features`, else with its default features.
    #[serde(default)]
    pub(crate) all_features: bool,
}

impl CorpusCrate {
    /// `name-version`: the directory of its sources and of its results in a run.
    pub(crate) fn id(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }
}

/// The file `corpus.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CorpusFile {
    crates: Vec<CorpusCrate>,
}

/// The crates of the corpus, in the order of `corpus.toml`; only those named in `only` when it is
/// not empty.
pub(crate) fn crates(only: &[String]) -> Result<Vec<CorpusCrate>> {
    let file: CorpusFile = toml::from_str(CORPUS).context("failed to parse xtask/corpus.toml")?;
    if only.is_empty() {
        return Ok(file.crates);
    }
    let unknown: Vec<&str> = only
        .iter()
        .filter(|name| !file.crates.iter().any(|c| &c.name == *name))
        .map(String::as_str)
        .collect();
    ensure!(
        unknown.is_empty(),
        "not crates of the corpus: {}",
        unknown.join(", ")
    );
    Ok(file
        .crates
        .into_iter()
        .filter(|c| only.contains(&c.name))
        .collect())
}

/// The directory of a corpus, outside the repository: `src/<crate>` holds the sources of each
/// crate, `runs/<label>` the results of a run, and `fetch/` and `target/` the packages that fetch
/// the crates and the builds of the analyses, while they run.
#[derive(Debug)]
pub(crate) struct Layout {
    root: PathBuf,
}

impl Layout {
    /// The layout of the corpus directory `root`.
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    /// The directory of the sources of the crates.
    pub(crate) fn sources(&self) -> PathBuf {
        self.root.join("src")
    }

    /// The sources of `krate`, a workspace of its own.
    pub(crate) fn source(&self, krate: &CorpusCrate) -> PathBuf {
        self.sources().join(krate.id())
    }

    /// The generated package that makes Cargo download `krate`.
    pub(crate) fn fetch_package(&self, krate: &CorpusCrate) -> PathBuf {
        self.root.join("fetch").join(krate.id())
    }

    /// The results of the run `label`.
    pub(crate) fn run(&self, label: &str) -> PathBuf {
        self.root.join("runs").join(label)
    }

    /// The target directory of the analysis of `krate` in the run `label`.
    pub(crate) fn target(&self, label: &str, krate: &CorpusCrate) -> PathBuf {
        self.root.join("target").join(label).join(krate.id())
    }
}

/// `work` applied to each of `items` by `jobs` threads, in the order of `items`.
pub(crate) fn parallel<T: Sync, R: Send>(
    items: &[T],
    jobs: NonZeroUsize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        for _ in 0..jobs.get().min(items.len()) {
            let tx = tx.clone();
            let (next, work) = (&next, &work);
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else { break };
                    if tx.send((index, work(item))).is_err() {
                        break;
                    }
                }
            });
        }
    });
    drop(tx);
    let mut done: Vec<(usize, R)> = rx.into_iter().collect();
    done.sort_unstable_by_key(|&(index, _)| index);
    done.into_iter().map(|(_, result)| result).collect()
}
