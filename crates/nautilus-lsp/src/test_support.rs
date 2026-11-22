//! Helpers shared by the module tests: a live server and schema files on disk.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tower_lsp_server::ls_types::Uri;
use tower_lsp_server::{ClientSocket, LspService};
use tower_service::Service;

use crate::backend::Backend;

/// A server wired to a socket the test reads notifications from.
pub(crate) fn service() -> (LspService<Backend>, ClientSocket) {
    LspService::new(Backend::new)
}

/// The same, after the `initialize` handshake, so that notifications the client
/// only accepts from an initialized server reach the socket.
pub(crate) async fn initialized_service() -> (LspService<Backend>, ClientSocket) {
    let (mut service, socket) = service();
    service
        .call(
            tower_lsp_server::jsonrpc::Request::build("initialize")
                .id(1)
                .params(serde_json::json!({ "capabilities": {} }))
                .finish(),
        )
        .await
        .expect("initialize service")
        .expect("initialize response");
    (service, socket)
}

/// Run `future` under a deadline.
///
/// The client channel holds a single message, so a handler publishing fewer
/// notifications than the test reads would deadlock both sides: the deadline
/// turns that into a failure.
pub(crate) async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("the server published every notification the test expects")
}

/// An empty directory of its own for `name`, recreated on every run.
pub(crate) fn schema_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nautilus-lsp-backend-{}-{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

pub(crate) fn file_uri(path: &Path) -> Uri {
    crate::workspace::file_uri(&std::fs::canonicalize(path).expect("canonical path"))
        .expect("file uri")
}

/// The spelling VS Code sends for a Windows path, `file:///c%3A/...`, which has
/// to resolve to the same file as [`file_uri`] (`file:///C%3A/...`).
#[cfg(windows)]
pub(crate) fn vscode_file_uri(path: &Path) -> Uri {
    vscode_spelling(file_uri(path).as_str())
        .parse::<Uri>()
        .expect("VS Code file URI")
}

/// Lower-case the drive letter of a Windows file URI and percent-encode its
/// colon, as VS Code writes it.
#[cfg(windows)]
pub(crate) fn vscode_spelling(uri: &str) -> String {
    let path_start = uri.find(":///").expect("file URI path") + 4;
    let rest = &uri[path_start..];
    let drive_len = if rest[1..].starts_with(':') {
        2
    } else if rest[1..4].eq_ignore_ascii_case("%3A") {
        4
    } else {
        panic!("{uri} has no Windows drive");
    };
    format!(
        "{}{}%3A{}",
        &uri[..path_start],
        rest[..1].to_ascii_lowercase(),
        &rest[drive_len..]
    )
}

#[cfg(not(windows))]
pub(crate) fn vscode_file_uri(path: &Path) -> Uri {
    file_uri(path)
}
