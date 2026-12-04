//! The schema an open document belongs to.
//!
//! A `.nautilus` file that declares `import "…"` is one piece of a larger
//! schema, and analysing it on its own turns every cross-file reference into an
//! error the developer did not make.  A [`Workspace`] assembles the open file
//! with everything it imports — reading unsaved buffers instead of disk where
//! the editor has one — analyses the assembled source once, and maps the
//! resulting spans back to the file and range each came from. A file in a
//! directory that is a schema of its own, as `--schema <dir>` reads it, is
//! assembled with the whole directory instead.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use nautilus_schema::{LineIndex, SchemaSet, Span, analysis::AnalysisResult};
use tower_lsp_server::ls_types::{Diagnostic, Range, Uri};

use crate::convert::{nautilus_diagnostic_to_lsp_with_index, span_to_range_with_index};

/// One file of an assembled schema, with what is needed to talk about it in LSP
/// terms.
struct WorkspaceFile {
    path: PathBuf,
    uri: Uri,
    start: usize,
    end: usize,
    source: String,
    line_index: LineIndex,
}

/// An open document assembled with the files it imports, analysed as one
/// schema.
pub struct Workspace {
    analysis: AnalysisResult,
    source: String,
    files: Vec<WorkspaceFile>,
}

impl Workspace {
    /// Assemble and analyse the schema rooted at `root`, reading each file from
    /// `open` when the editor holds a buffer for it.
    ///
    /// Returns `None` when the file cannot be read at all — an unsaved
    /// `untitled:` buffer has no path, and a document the client sent for a
    /// deleted file has nothing to assemble.
    #[cfg(test)]
    pub fn load(root: &Path, open: &HashMap<PathBuf, String>) -> Option<Workspace> {
        Self::load_inner(root, None, open)
    }

    /// Assemble a workspace while preserving the root URI exactly as the
    /// editor sent it. VS Code percent-encodes the Windows drive colon, and
    /// diagnostics must use the same URI spelling to attach to the document.
    pub fn load_for_uri(
        root: &Path,
        root_uri: &Uri,
        open: &HashMap<PathBuf, String>,
    ) -> Option<Workspace> {
        Self::load_inner(root, Some(root_uri), open)
    }

    fn load_inner(
        root: &Path,
        root_uri: Option<&Uri>,
        open: &HashMap<PathBuf, String>,
    ) -> Option<Workspace> {
        let assembled_from = schema_directory(root, open).unwrap_or_else(|| root.to_path_buf());
        let set =
            SchemaSet::load_path_with(&assembled_from, &|path| open.get(&canonical(path)).cloned())
                .ok()?;
        let root = canonical(root);

        let files = set
            .files()
            .filter_map(|file| {
                let path = canonical(file.path);
                let uri = root_uri
                    .filter(|_| path == root)
                    .cloned()
                    .or_else(|| file_uri(&path))?;
                Some(WorkspaceFile {
                    path,
                    uri,
                    start: file.start,
                    end: file.start + file.source.len(),
                    source: file.source.to_string(),
                    line_index: LineIndex::new(file.source),
                })
            })
            .collect();

        Some(Workspace {
            analysis: set.analyze(),
            source: set.source().to_string(),
            files,
        })
    }

    /// The assembled source every offset in this workspace refers to.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The analysis of the assembled source.
    pub fn analysis(&self) -> &AnalysisResult {
        &self.analysis
    }

    /// Byte offset at which `uri`'s text starts in the assembled source.
    pub fn base_of(&self, uri: &Uri) -> Option<usize> {
        self.file_for_uri(uri).map(|file| file.start)
    }

    /// Whether `uri` is one of the files this workspace was assembled from.
    pub fn contains(&self, uri: &Uri) -> bool {
        self.file_for_uri(uri).is_some()
    }

    /// The files this workspace was assembled from.
    pub fn uris(&self) -> impl Iterator<Item = &Uri> {
        self.files.iter().map(|file| &file.uri)
    }

    /// Diagnostics grouped by the file they belong to.
    ///
    /// Every file of the workspace gets an entry, empty ones included, so that
    /// a problem fixed in one file clears the squiggle it left in another.
    pub fn diagnostics(&self) -> Vec<(Uri, Vec<Diagnostic>)> {
        let mut grouped: Vec<(Uri, Vec<Diagnostic>)> = self
            .files
            .iter()
            .map(|file| (file.uri.clone(), Vec::new()))
            .collect();

        for diagnostic in &self.analysis.diagnostics {
            let Some(index) = self.index_at(diagnostic.span.start) else {
                continue;
            };
            let file = &self.files[index];
            let local = nautilus_schema::diagnostic::Diagnostic {
                severity: diagnostic.severity,
                message: diagnostic.message.clone(),
                span: self.local_span(file, diagnostic.span),
                first_definition: diagnostic.first_definition,
            };
            grouped[index].1.push(nautilus_diagnostic_to_lsp_with_index(
                &file.source,
                &file.line_index,
                &local,
                |span| self.locate(span),
            ));
        }

        grouped
    }

    /// The file and range an assembled-source span points at.
    pub fn locate(&self, span: Span) -> Option<(Uri, Range)> {
        let index = self.index_at(span.start)?;
        let file = &self.files[index];
        let local = self.local_span(file, span);
        Some((
            file.uri.clone(),
            span_to_range_with_index(&file.source, &file.line_index, &local),
        ))
    }

    fn index_at(&self, offset: usize) -> Option<usize> {
        self.files
            .iter()
            .position(|file| offset >= file.start && offset < file.end)
    }

    fn file_for_uri(&self, uri: &Uri) -> Option<&WorkspaceFile> {
        if let Some(file) = self.files.iter().find(|file| &file.uri == uri) {
            return Some(file);
        }
        let path = canonical(&file_path_from_uri(uri)?);
        self.files.iter().find(|file| file.path == path)
    }

    /// Rebase `span` from the assembled source onto `file`, clamped to it: a
    /// span that runs past the end of one file would otherwise highlight into
    /// the next.
    fn local_span(&self, file: &WorkspaceFile, span: Span) -> Span {
        let start = span.start.saturating_sub(file.start);
        let end = span.end.min(file.end).saturating_sub(file.start);
        Span::new(start, end.max(start))
    }
}

/// The directory of `document` when that directory is a schema of its own,
/// the way `nautilus … --schema <dir>` assembles every `.nautilus` file
/// directly inside it.
///
/// A directory qualifies with two or more files, exactly one `datasource`
/// among them and no `import`: a schema that imports is assembled by
/// following its imports, and a folder of independent schemas (one
/// datasource each, or none) keeps analysing each file on its own.
fn schema_directory(document: &Path, open: &HashMap<PathBuf, String>) -> Option<PathBuf> {
    let dir = document.parent()?;
    let paths = nautilus_schema::discover_schema_paths(dir).ok()?;
    if paths.len() < 2 {
        return None;
    }

    let mut datasources = 0;
    for path in &paths {
        let source = match open.get(&canonical(path)) {
            Some(buffer) => buffer.clone(),
            None => std::fs::read_to_string(path).ok()?,
        };
        for line in source.lines().map(str::trim_start) {
            if line.starts_with("import ") || line.starts_with("import\"") {
                return None;
            }
            if line.starts_with("datasource ") {
                datasources += 1;
            }
        }
    }
    (datasources == 1).then(|| dir.to_path_buf())
}

/// The path under which an open document is looked up, so that the same file
/// reached through a symlink or a `..` is recognised as the one the editor
/// holds.
pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The `file:` URI of a local path.
///
/// [`canonical`] returns Windows paths in the verbatim `\\?\C:\` form, which
/// `Uri::from_file_path` would spell `file://///%3F/C%3A/...`, a URI no editor
/// opens; the prefix is dropped first so the URI starts at the drive.
pub fn file_uri(path: &Path) -> Option<Uri> {
    #[cfg(windows)]
    let path = &without_verbatim_prefix(path);
    Uri::from_file_path(path)
}

/// `\\?\C:\dir` as `C:\dir` and `\\?\UNC\server\share` as `\\server\share`.
#[cfg(windows)]
fn without_verbatim_prefix(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};

    let mut components = path.components();
    let head = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(disk) => format!("{}:", char::from(disk)),
            Prefix::VerbatimUNC(server, share) => format!(
                "\\\\{}\\{}",
                server.to_string_lossy(),
                share.to_string_lossy()
            ),
            _ => return path.to_path_buf(),
        },
        _ => return path.to_path_buf(),
    };
    Path::new(&head).components().chain(components).collect()
}

/// Convert a client document URI into a local path.
///
/// Only `file:` URIs name one. The path is percent-decoded, so VS Code's
/// Windows spelling `file:///c%3A/...` reads as `c:/...` as well.
pub fn file_path_from_uri(uri: &Uri) -> Option<PathBuf> {
    if !uri.scheme().as_str().eq_ignore_ascii_case("file") {
        return None;
    }
    uri.to_file_path().map(std::borrow::Cow::into_owned)
}

#[cfg(test)]
mod tests {
    use super::{Workspace, canonical};
    use std::collections::HashMap;
    use tower_lsp_server::ls_types::DiagnosticSeverity;

    fn write(dir: &std::path::Path, name: &str, contents: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("write schema file");
        path
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nautilus-lsp-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn a_canonical_path_becomes_a_uri_that_names_the_same_file() {
        let root = write(
            &temp_dir("canonical-uri"),
            "schema.nautilus",
            "model User { id Int @id }",
        );
        let path = canonical(&root);
        let uri = super::file_uri(&path).expect("file uri");

        assert!(uri.as_str().starts_with("file:///"), "{}", uri.as_str());
        assert!(!uri.as_str().contains("%3F"), "{}", uri.as_str());
        assert_eq!(
            super::file_path_from_uri(&uri).map(|path| canonical(&path)),
            Some(path)
        );
    }

    #[cfg(windows)]
    #[test]
    fn vscode_percent_encoded_windows_drive_uri_resolves_to_a_path() {
        use super::file_path_from_uri;
        use tower_lsp_server::ls_types::Uri;

        let root = write(
            &temp_dir("encoded-uri"),
            "schema.nautilus",
            "model User { id Int @id }",
        );
        let expected = canonical(&root);
        let serialized = super::file_uri(&expected).unwrap().as_str().to_string();
        let uri = crate::test_support::vscode_spelling(&serialized)
            .parse::<Uri>()
            .unwrap();
        assert!(uri.as_str().contains("%3A"), "{}", uri.as_str());

        assert_eq!(
            file_path_from_uri(&uri).map(|path| canonical(&path)),
            Some(expected)
        );
    }

    #[test]
    fn imported_declarations_resolve_and_leave_no_diagnostics() {
        let dir = temp_dir("resolves");
        write(&dir, "enums.nautilus", "enum Role {\n  USER\n}\n");
        let root = write(
            &dir,
            "user.nautilus",
            "import \"./enums.nautilus\"\n\nmodel User {\n  id   Int  @id\n  role Role\n}\n",
        );

        let workspace = Workspace::load(&root, &HashMap::new()).expect("workspace");
        for (uri, diagnostics) in workspace.diagnostics() {
            assert!(
                diagnostics.is_empty(),
                "unexpected diagnostics for {}: {:?}",
                uri.as_str(),
                diagnostics
            );
        }
        assert_eq!(workspace.diagnostics().len(), 2, "both files are analysed");
    }

    #[test]
    fn a_file_without_imports_still_sees_only_itself() {
        let dir = temp_dir("isolated");
        write(&dir, "enums.nautilus", "enum Role {\n  USER\n}\n");
        let root = write(
            &dir,
            "user.nautilus",
            "model User {\n  id   Int  @id\n  role Role\n}\n",
        );

        let workspace = Workspace::load(&root, &HashMap::new()).expect("workspace");
        assert_eq!(
            workspace.diagnostics().len(),
            1,
            "a file that imports nothing is a schema of one file"
        );
        let diagnostics = workspace.diagnostics();
        assert!(
            diagnostics
                .iter()
                .any(|(_, diags)| diags.iter().any(|d| d.message.contains("Role")))
        );
    }

    #[test]
    fn a_directory_schema_is_assembled_like_the_cli_does() {
        let dir = temp_dir("directory-schema");
        write(
            &dir,
            "main.nautilus",
            "datasource db {\n  provider = \"postgresql\"\n  url      = env(\"DATABASE_URL\")\n}\n",
        );
        write(
            &dir,
            "owner.nautilus",
            "model Owner {\n  id    Int     @id\n  items Thing[]\n}\n",
        );
        let thing = write(
            &dir,
            "thing.nautilus",
            "model Thing {\n  id      Int   @id\n  ownerId Int\n  owner   Owner @relation(fields: [ownerId], references: [id])\n}\n",
        );

        let workspace = Workspace::load(&thing, &HashMap::new()).expect("workspace");
        let diagnostics = workspace.diagnostics();
        assert_eq!(
            diagnostics.len(),
            3,
            "every file of the directory is analysed"
        );
        for (uri, diags) in diagnostics {
            assert!(
                diags.is_empty(),
                "unexpected diagnostics for {}: {:?}",
                uri.as_str(),
                diags
            );
        }
    }

    #[test]
    fn a_folder_of_independent_schemas_keeps_each_file_on_its_own() {
        let dir = temp_dir("independent-schemas");
        let datasource =
            "datasource db {\n  provider = \"sqlite\"\n  url      = \"file:a.db\"\n}\n";
        let first = write(
            &dir,
            "first.nautilus",
            &format!("{datasource}\nmodel User {{\n  id Int @id\n}}\n"),
        );
        write(
            &dir,
            "second.nautilus",
            &format!("{datasource}\nmodel User {{\n  id Int @id\n}}\n"),
        );

        let workspace = Workspace::load(&first, &HashMap::new()).expect("workspace");
        let diagnostics = workspace.diagnostics();
        assert_eq!(diagnostics.len(), 1, "two datasources: not one schema");
        assert!(diagnostics[0].1.is_empty(), "{:?}", diagnostics[0].1);
    }

    #[test]
    fn diagnostics_are_reported_against_the_file_that_holds_them() {
        let dir = temp_dir("per-file");
        write(
            &dir,
            "post.nautilus",
            "model Post {\n  id   Int  @id\n  tag  Nope\n}\n",
        );
        let root = write(
            &dir,
            "user.nautilus",
            "import \"./post.nautilus\"\n\nmodel User {\n  id Int @id\n}\n",
        );

        let workspace = Workspace::load(&root, &HashMap::new()).expect("workspace");
        let diagnostics = workspace.diagnostics();
        let (_, post_diags) = diagnostics
            .iter()
            .find(|(uri, _)| uri.path().as_str().ends_with("post.nautilus"))
            .expect("post.nautilus is part of the workspace");
        assert_eq!(post_diags.len(), 1, "{:?}", post_diags);
        assert_eq!(post_diags[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(post_diags[0].range.start.line, 2);

        let (_, user_diags) = diagnostics
            .iter()
            .find(|(uri, _)| uri.path().as_str().ends_with("user.nautilus"))
            .expect("the root file is part of the workspace");
        assert!(user_diags.is_empty(), "{:?}", user_diags);
    }

    #[test]
    fn unsaved_buffers_win_over_what_is_on_disk() {
        let dir = temp_dir("overlay");
        let imported = write(&dir, "enums.nautilus", "enum Role {\n  USER\n}\n");
        let root = write(
            &dir,
            "user.nautilus",
            "import \"./enums.nautilus\"\n\nmodel User {\n  id    Int    @id\n  status Status\n}\n",
        );

        let mut open = HashMap::new();
        open.insert(
            canonical(&imported),
            "enum Role {\n  USER\n}\n\nenum Status {\n  ACTIVE\n}\n".to_string(),
        );

        let workspace = Workspace::load(&root, &open).expect("workspace");
        for (uri, diagnostics) in workspace.diagnostics() {
            assert!(
                diagnostics.is_empty(),
                "unexpected diagnostics for {}: {:?}",
                uri.as_str(),
                diagnostics
            );
        }
    }

    #[test]
    fn an_unresolved_import_is_reported_on_the_import_statement() {
        let dir = temp_dir("missing");
        let root = write(
            &dir,
            "user.nautilus",
            "import \"./gone.nautilus\"\n\nmodel User {\n  id Int @id\n}\n",
        );

        let workspace = Workspace::load(&root, &HashMap::new()).expect("workspace");
        let diagnostics = workspace.diagnostics();
        let (_, diags) = diagnostics.first().expect("the root file");
        assert_eq!(diags.len(), 1, "{:?}", diags);
        assert!(diags[0].message.contains("gone.nautilus"), "{:?}", diags[0]);
        assert_eq!(diags[0].range.start.line, 0);
    }
}
