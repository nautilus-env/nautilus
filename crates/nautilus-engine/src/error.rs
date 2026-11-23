//! Errors that stop the engine from starting or from serving requests.
//!
//! A failure inside one request never surfaces here: it becomes a JSON-RPC
//! error on that request ([`nautilus_protocol::ProtocolError`]) and the engine
//! keeps serving.

use std::io;
use std::path::PathBuf;

use nautilus_connector::ConnectorError;
use nautilus_migrate::MigrationError;
use nautilus_schema::SchemaError;

/// Why the engine could not start, or stopped serving.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EngineError {
    /// The engine command line could not be parsed.
    #[error("{0}")]
    InvalidArguments(String),

    /// No schema path was given and the working directory holds no
    /// `.nautilus` file.
    #[error(
        "No .nautilus schema file found in current directory.\n\n\
         Hint: Pass --schema <path> or create a .nautilus file in the current directory."
    )]
    SchemaNotFound,

    /// The schema file, or a file it imports, could not be read.
    #[error("could not read the schema at {}", path.display())]
    SchemaRead {
        /// The path the engine was asked to load.
        path: PathBuf,
        /// What reading it failed with.
        #[source]
        source: io::Error,
    },

    /// The schema did not parse or validate.
    #[error("{rendered}")]
    InvalidSchema {
        /// The first error the validator reported.
        error: SchemaError,
        /// `error` rendered against the schema source, with its location.
        rendered: String,
    },

    /// The schema declares no `datasource` block.
    #[error("No datasource found in schema")]
    MissingDatasource,

    /// The datasource names a provider the engine cannot connect to.
    #[error("Unsupported database provider: {0}")]
    UnsupportedProvider(String),

    /// No database URL could be resolved: none was given, or an `env(...)`
    /// reference names a variable that is not set.
    #[error("{0}")]
    DatabaseUrl(String),

    /// Connecting to the database, or running a statement on it, failed.
    #[error(transparent)]
    Connector(#[from] ConnectorError),

    /// The `--migrate` statements could not be generated from the schema.
    #[error(transparent)]
    Migration(#[from] MigrationError),

    /// Reading the working directory or the request stream failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}
