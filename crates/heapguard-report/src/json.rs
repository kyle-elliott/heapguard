//! The JSON files of reports, caches and the workspace index.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

/// How [`save`] writes a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// Indented, for the documents that people read: reports, the configuration of a run.
    Pretty,
    /// Without whitespace, for the summary caches, which only the lint reads: indentation would
    /// make up about a third of their bytes.
    Compact,
}

/// A JSON file that could not be read or written.
#[derive(Debug)]
pub enum JsonFileError {
    /// The file could not be read.
    Read {
        /// The file.
        path: PathBuf,
        /// The failure of the read.
        source: io::Error,
    },
    /// The file does not hold the expected JSON document.
    Parse {
        /// The file.
        path: PathBuf,
        /// The failure of the parse.
        source: serde_json::Error,
    },
    /// The document could not be encoded as JSON.
    Encode {
        /// The file.
        path: PathBuf,
        /// The failure of the encoding.
        source: serde_json::Error,
    },
    /// The file or its directory could not be written.
    Write {
        /// The file.
        path: PathBuf,
        /// The failure of the write.
        source: io::Error,
    },
}

impl JsonFileError {
    /// The file that failed.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Read { path, .. }
            | Self::Parse { path, .. }
            | Self::Encode { path, .. }
            | Self::Write { path, .. } => path,
        }
    }
}

impl fmt::Display for JsonFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let action = match self {
            Self::Read { .. } => "read",
            Self::Parse { .. } => "parse",
            Self::Encode { .. } => "encode",
            Self::Write { .. } => "write",
        };
        write!(f, "cannot {action} {}", self.path().display())
    }
}

impl std::error::Error for JsonFileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } | Self::Write { source, .. } => Some(source),
            Self::Parse { source, .. } | Self::Encode { source, .. } => Some(source),
        }
    }
}

/// Implements `load_json` and `save_json` for each JSON document type of the list, which
/// `save_json` writes indented, or without whitespace after `compact:`.
macro_rules! json_file_methods {
    (compact: $($doc:ty),+ $(,)?) => {$(
        $crate::json::json_file_methods!(@impl $doc, Compact);
    )+};
    ($($doc:ty),+ $(,)?) => {$(
        $crate::json::json_file_methods!(@impl $doc, Pretty);
    )+};
    (@impl $doc:ty, $layout:ident) => {
        impl $doc {
            /// Reads the JSON file of `path`.
            ///
            /// # Errors
            ///
            /// When the file cannot be read or does not hold this document.
            pub fn load_json(path: &std::path::Path) -> Result<Self, $crate::JsonFileError> {
                $crate::json::load(path)
            }

            /// Writes the document to `path` as JSON, creating its directory.
            ///
            /// # Errors
            ///
            /// When the directory or the file cannot be written.
            pub fn save_json(&self, path: &std::path::Path) -> Result<(), $crate::JsonFileError> {
                $crate::json::save(self, path, $crate::json::Layout::$layout)
            }
        }
    };
}
pub(crate) use json_file_methods;

/// True if `path` names a `*.json` file.
fn is_json(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json")
}

/// Reads the JSON document of `path`.
pub(crate) fn load<T: DeserializeOwned>(path: &Path) -> Result<T, JsonFileError> {
    let content = fs::read_to_string(path).map_err(|source| JsonFileError::Read {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_str(&content).map_err(|source| JsonFileError::Parse {
        path: path.to_owned(),
        source,
    })
}

/// Writes `value` to `path` as JSON in the layout `layout`, creating the directory of the file.
pub(crate) fn save<T: Serialize>(
    value: &T,
    path: &Path,
    layout: Layout,
) -> Result<(), JsonFileError> {
    let write_error = |source| JsonFileError::Write {
        path: path.to_owned(),
        source,
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(write_error)?;
    }
    let mut writer = io::BufWriter::new(fs::File::create(path).map_err(write_error)?);
    match layout {
        Layout::Pretty => serde_json::to_writer_pretty(&mut writer, value),
        Layout::Compact => serde_json::to_writer(&mut writer, value),
    }
    .map_err(|source| {
        if source.is_io() {
            write_error(io::Error::from(source))
        } else {
            JsonFileError::Encode {
                path: path.to_owned(),
                source,
            }
        }
    })?;
    writer.flush().map_err(write_error)
}

/// Loads every `*.json` file in `dir`, returning the first read/parse error.
pub(crate) fn load_dir<T: DeserializeOwned>(dir: &Path) -> Result<Vec<T>, JsonFileError> {
    let entries = fs::read_dir(dir).map_err(|source| JsonFileError::Read {
        path: dir.to_owned(),
        source,
    })?;
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| JsonFileError::Read {
            path: dir.to_owned(),
            source,
        })?;
        let path = entry.path();
        if is_json(&path) {
            out.push(load(&path)?);
        }
    }
    Ok(out)
}

/// Loads every readable `*.json` file in `dir`, skipping unreadable or incompatible files.
pub(crate) fn load_dir_best_effort<T: DeserializeOwned>(dir: &Path) -> Vec<T> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if is_json(&path)
                && let Ok(doc) = load(&path)
            {
                out.push(doc);
            }
        }
    }
    out
}
