//! LSP [`LanguageServer`] implementation for nautilus schemas.
//!
//! All schema intelligence (parse, validate, complete, hover, definitions,
//! references, rename, outline, folding) lives in `nautilus-schema`; this
//! module is pure glue. It owns the sequence —
//! analyse, publish, refresh the documents that share the schema — while
//! [`crate::documents`] holds the cache and the assembly, and
//! [`crate::diagnostics`] decides which file each squiggle belongs to.

use std::collections::{HashMap, HashSet};

use nautilus_schema::analysis::{DocumentSymbolKind, RenameError};
use tower_lsp_server::jsonrpc::{Error as LspError, ErrorCode, Result as LspResult};
use tower_lsp_server::ls_types::{
    CompletionItem, CompletionParams, CompletionResponse, DidChangeTextDocumentParams,
    DidChangeWatchedFilesParams, DidChangeWatchedFilesRegistrationOptions,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DidSaveTextDocumentParams,
    DocumentFormattingParams, DocumentHighlight, DocumentHighlightKind, DocumentHighlightParams,
    DocumentSymbolParams, DocumentSymbolResponse, FileSystemWatcher, FoldingRange,
    FoldingRangeParams, GlobPattern, GotoDefinitionParams, GotoDefinitionResponse, Hover,
    HoverParams, InitializeParams, InitializeResult, InitializedParams, Location, MessageType,
    OneOf, PrepareRenameResponse, ReferenceParams, Registration, RenameParams, SemanticTokens,
    SemanticTokensParams, SemanticTokensResult, ServerInfo, TextDocumentPositionParams, TextEdit,
    Uri, WorkspaceEdit, WorkspaceSymbol, WorkspaceSymbolParams, WorkspaceSymbolResponse,
};
use tower_lsp_server::{Client, LanguageServer};

use crate::capabilities::server_capabilities;
use crate::convert::{
    document_symbol_to_lsp, folding_range_to_lsp, hover_info_to_lsp_with_index,
    nautilus_completion_to_lsp_with_index, offset_to_position_with_index,
    position_to_offset_with_index, span_to_range_with_index, symbol_kind,
};
use crate::diagnostics::Diagnostics;
use crate::document::DocumentState;
use crate::documents::Documents;
use crate::import_completion::import_path_completions;
use crate::workspace::{canonical, file_path_from_uri};

/// The LSP backend.  Holds the client handle and the per-document cache.
///
/// The server handles several messages at once, and a handler suspends while
/// its diagnostics are sent. Every notification therefore updates the cache
/// before its first suspension point, so an incremental edit always applies to
/// the text the previous edit left and a request sees every edit sent before
/// it; only sending waits its turn, in [`Diagnostics::publish`].
pub struct Backend {
    client: Client,
    pub(crate) documents: Documents,
    diagnostics: Diagnostics,
}

impl Backend {
    pub fn new(client: Client) -> Self {
        Self {
            diagnostics: Diagnostics::new(client.clone()),
            documents: Documents::new(),
            client,
        }
    }

    /// Re-run analysis on `source` at `version`, store the result, publish
    /// diagnostics, and refresh the documents that share its schema.
    ///
    /// A newer edit of `uri` stored meanwhile refreshes those documents itself,
    /// so this one stops.
    async fn reanalyze(&self, uri: Uri, source: String, version: Option<i32>) {
        if self.documents.keep_if_current(&uri, &source, version) {
            return;
        }

        let generation = self.reanalyze_only(uri.clone(), source, version).await;
        for related in self.documents.related(&uri) {
            if !self.documents.is_latest(&uri, generation) {
                return;
            }
            self.reanalyze_current(related).await;
        }
    }

    /// Analyze one document, store it and publish its diagnostics, without
    /// touching the documents that share its schema; returns the generation
    /// the analysis was stored as.
    async fn reanalyze_only(&self, uri: Uri, source: String, version: Option<i32>) -> u64 {
        let state = self.documents.analyze(&uri, source, version);
        let batches = Diagnostics::batches(&uri, &state, &self.documents);
        let generation = self.documents.store(uri.clone(), state);
        self.diagnostics
            .publish(&uri, generation, batches, &self.documents)
            .await;
        generation
    }

    /// Re-analyze `uri` with the text it holds now, if it is still open.
    ///
    /// The text is read here rather than when the caller listed the document,
    /// because an edit to it may have arrived while earlier diagnostics were
    /// being sent.
    async fn reanalyze_current(&self, uri: Uri) {
        let Some((source, version)) = self.documents.text(&uri) else {
            return;
        };
        self.reanalyze_only(uri, source, version).await;
    }

    /// Re-analyze every open document, used when a file changed on disk outside
    /// the editor.
    async fn refresh_all(&self) {
        for uri in self.documents.open() {
            self.reanalyze_current(uri).await;
        }
    }
}

/// A refused rename as the error the editor shows, with the LSP
/// `RequestFailed` code.
fn rename_refused(state: &DocumentState, uri: &Uri, error: RenameError) -> LspError {
    let message = error.format_with_locations(|span| {
        let (uri, range) = state.locate(uri, span)?;
        let file = file_path_from_uri(&uri).map_or_else(
            || uri.as_str().to_string(),
            |path| path.display().to_string(),
        );
        Some(format!(
            "{file}:{}:{}",
            range.start.line + 1,
            range.start.character + 1
        ))
    });
    LspError {
        code: ErrorCode::ServerError(-32803),
        message: message.into(),
        data: None,
    }
}

/// Whether the characters of `query` appear in `name` in order, ignoring case,
/// the way editors filter symbol lists.
fn matches_query(name: &str, query: &str) -> bool {
    let mut name = name.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|wanted| name.any(|c| c == wanted))
}

impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> LspResult<InitializeResult> {
        Ok(InitializeResult {
            offset_encoding: None,
            capabilities: server_capabilities(&params.capabilities),
            server_info: Some(ServerInfo {
                name: "nautilus-lsp".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
        })
    }

    async fn initialized(&self, _params: InitializedParams) {
        // Imported files are often not open in the editor, so the only notice
        // of them changing comes from the client watching the filesystem.
        let watcher = Registration {
            id: "nautilus-watch-schemas".to_string(),
            method: "workspace/didChangeWatchedFiles".to_string(),
            register_options: serde_json::to_value(DidChangeWatchedFilesRegistrationOptions {
                watchers: vec![FileSystemWatcher {
                    glob_pattern: GlobPattern::String("**/*.nautilus".to_string()),
                    kind: None,
                }],
            })
            .ok(),
        };
        let _ = self.client.register_capability(vec![watcher]).await;

        self.client
            .log_message(MessageType::INFO, "nautilus-lsp initialized")
            .await;
    }

    async fn shutdown(&self) -> LspResult<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let document = params.text_document;
        self.reanalyze(document.uri, document.text, Some(document.version))
            .await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;
        let version = params.text_document.version;
        let changes = params.content_changes;

        let Some(source) = self
            .documents
            .get(&uri)
            .map(|state| state.apply_content_changes(&changes))
            .or_else(|| {
                changes
                    .into_iter()
                    .next()
                    .filter(|change| change.range.is_none())
                    .map(|change| change.text)
            })
        else {
            return;
        };

        self.reanalyze(uri, source, Some(version)).await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        self.documents.close(&uri);
        self.diagnostics.clear(&uri).await;
    }

    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        if params.changes.is_empty() {
            return;
        }
        self.refresh_all().await;
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        let uri = params.text_document.uri;
        let version = self.documents.version(&uri);
        // `include_text` is set to true in ServerCapabilities, so `text` is
        // always present.  Fall back to the cache only as a safety net.
        if let Some(text) = params.text {
            self.reanalyze(uri, text, version).await;
        } else if let Some(state) = self.documents.get(&uri) {
            let source = state.source.clone();
            drop(state);
            self.reanalyze(uri, source, version).await;
        }
    }

    async fn completion(&self, params: CompletionParams) -> LspResult<Option<CompletionResponse>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;

        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let offset = position_to_offset_with_index(&state.source, &state.line_index, pos);
        if let Some(path) = file_path_from_uri(uri)
            && let Some(items) =
                import_path_completions(&state.source, &state.line_index, offset, &path)
        {
            return Ok(Some(CompletionResponse::Array(items)));
        }
        let items = state.completion(offset);
        let lsp_items: Vec<CompletionItem> = items
            .iter()
            .map(|item| {
                nautilus_completion_to_lsp_with_index(
                    &state.source,
                    &state.line_index,
                    &state.analysis.tokens,
                    offset,
                    item,
                )
            })
            .collect();

        Ok(Some(CompletionResponse::Array(lsp_items)))
    }

    async fn hover(&self, params: HoverParams) -> LspResult<Option<Hover>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;

        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let offset = position_to_offset_with_index(&state.source, &state.line_index, pos);

        Ok(state
            .hover(offset)
            .as_ref()
            .map(|h| hover_info_to_lsp_with_index(&state.source, &state.line_index, h)))
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> LspResult<Option<GotoDefinitionResponse>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;

        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let offset = position_to_offset_with_index(&state.source, &state.line_index, pos);

        let Some(span) = state.goto_definition(offset) else {
            return Ok(None);
        };

        // With a workspace the span is an offset into the assembled schema, so
        // the definition may well live in an imported file.
        Ok(state
            .locate(uri, span)
            .map(|(uri, range)| GotoDefinitionResponse::Scalar(Location { uri, range })))
    }

    async fn references(&self, params: ReferenceParams) -> LspResult<Option<Vec<Location>>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;

        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let offset = position_to_offset_with_index(&state.source, &state.line_index, pos);
        let Some(found) = state.references(offset) else {
            return Ok(None);
        };

        let declaration = params
            .context
            .include_declaration
            .then_some(found.declaration);
        Ok(Some(
            declaration
                .into_iter()
                .chain(found.references)
                .filter_map(|span| state.locate(uri, span))
                .map(|(uri, range)| Location { uri, range })
                .collect(),
        ))
    }

    async fn document_highlight(
        &self,
        params: DocumentHighlightParams,
    ) -> LspResult<Option<Vec<DocumentHighlight>>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;

        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let offset = position_to_offset_with_index(&state.source, &state.line_index, pos);
        let Some(found) = state.references(offset) else {
            return Ok(None);
        };

        let declaration = std::iter::once((found.declaration, DocumentHighlightKind::WRITE));
        let mentions = found
            .references
            .into_iter()
            .map(|span| (span, DocumentHighlightKind::READ));
        Ok(Some(
            declaration
                .chain(mentions)
                .filter_map(|(span, kind)| {
                    let range = state.range_in_document(span)?;
                    Some(DocumentHighlight {
                        range,
                        kind: Some(kind),
                    })
                })
                .collect(),
        ))
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> LspResult<Option<PrepareRenameResponse>> {
        let uri = &params.text_document.uri;
        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let offset =
            position_to_offset_with_index(&state.source, &state.line_index, params.position);
        let Some(span) = state
            .prepare_rename(offset)
            .map_err(|error| rename_refused(&state, uri, error))?
        else {
            return Ok(None);
        };

        Ok(Some(PrepareRenameResponse::RangeWithPlaceholder {
            range: span_to_range_with_index(&state.source, &state.line_index, &span),
            placeholder: span.slice(&state.source).to_string(),
        }))
    }

    async fn rename(&self, params: RenameParams) -> LspResult<Option<WorkspaceEdit>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;

        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let offset = position_to_offset_with_index(&state.source, &state.line_index, pos);
        let edits = state
            .rename(offset, &params.new_name)
            .map_err(|error| rename_refused(&state, uri, error))?;

        let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
        for edit in edits {
            let (target, range) = state.locate(uri, edit.span).ok_or_else(|| {
                LspError::invalid_params("A mention of the renamed name lies outside the schema")
            })?;
            changes.entry(target).or_default().push(TextEdit {
                range,
                new_text: edit.new_text,
            });
        }

        Ok(Some(WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        }))
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> LspResult<Option<DocumentSymbolResponse>> {
        let Some(state) = self.documents.get(&params.text_document.uri) else {
            return Ok(None);
        };
        let symbols = state
            .document_symbols()
            .iter()
            .map(|symbol| document_symbol_to_lsp(&state.source, &state.line_index, symbol))
            .collect();
        Ok(Some(DocumentSymbolResponse::Nested(symbols)))
    }

    /// The declarations of every schema an open document belongs to, imported
    /// files included; a file no open document reaches is not searched.
    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> LspResult<Option<WorkspaceSymbolResponse>> {
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for uri in self.documents.open() {
            let Some(state) = self.documents.get(&uri) else {
                continue;
            };
            for block in state.schema_symbols() {
                let members = block
                    .children
                    .iter()
                    .filter(|member| {
                        !matches!(
                            member.kind,
                            DocumentSymbolKind::ConfigField | DocumentSymbolKind::Argument
                        )
                    })
                    .map(|member| (member, Some(block.name.as_str())));
                for (symbol, container) in std::iter::once((&block, None)).chain(members) {
                    if !matches_query(&symbol.name, &params.query) {
                        continue;
                    }
                    let Some((target, range)) = state.locate(&uri, symbol.name_span) else {
                        continue;
                    };
                    let file = file_path_from_uri(&target)
                        .map(|path| canonical(&path).to_string_lossy().into_owned())
                        .unwrap_or_else(|| target.as_str().to_string());
                    if !seen.insert((file, range.start.line, range.start.character)) {
                        continue;
                    }
                    found.push(WorkspaceSymbol {
                        name: symbol.name.clone(),
                        kind: symbol_kind(symbol.kind),
                        tags: None,
                        container_name: container.map(str::to_string),
                        location: OneOf::Left(Location { uri: target, range }),
                        data: None,
                    });
                }
            }
        }
        Ok(Some(WorkspaceSymbolResponse::Nested(found)))
    }

    async fn folding_range(
        &self,
        params: FoldingRangeParams,
    ) -> LspResult<Option<Vec<FoldingRange>>> {
        let Some(state) = self.documents.get(&params.text_document.uri) else {
            return Ok(None);
        };
        Ok(Some(
            state
                .folding_ranges()
                .iter()
                .map(folding_range_to_lsp)
                .collect(),
        ))
    }

    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> LspResult<Option<SemanticTokensResult>> {
        let uri = &params.text_document.uri;
        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let Some(data) = state.semantic_tokens() else {
            return Ok(None);
        };

        Ok(Some(SemanticTokensResult::Tokens(SemanticTokens {
            result_id: None,
            data: data.to_vec(),
        })))
    }

    async fn formatting(
        &self,
        params: DocumentFormattingParams,
    ) -> LspResult<Option<Vec<TextEdit>>> {
        let uri = &params.text_document.uri;
        let Some(state) = self.documents.get(uri) else {
            return Ok(None);
        };
        let Some(formatted) = state.formatted() else {
            return Ok(None);
        };
        if formatted == state.source {
            return Ok(Some(Vec::new()));
        }

        let edit = TextEdit {
            range: tower_lsp_server::ls_types::Range {
                start: tower_lsp_server::ls_types::Position::new(0, 0),
                end: offset_to_position_with_index(
                    &state.source,
                    &state.line_index,
                    state.source.len(),
                ),
            },
            new_text: formatted.to_string(),
        };

        Ok(Some(vec![edit]))
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use tower_lsp_server::LanguageServer;
    use tower_lsp_server::ls_types::PublishDiagnosticsParams;
    use tower_lsp_server::ls_types::{
        CompletionParams, DidChangeTextDocumentParams, DidOpenTextDocumentParams,
        DidSaveTextDocumentParams, DocumentFormattingParams, DocumentHighlightKind,
        DocumentHighlightParams, DocumentSymbolParams, DocumentSymbolResponse, FoldingRangeParams,
        GotoDefinitionParams, Position, PrepareRenameResponse, Range, ReferenceContext,
        ReferenceParams, RenameParams, SymbolKind, TextDocumentContentChangeEvent,
        TextDocumentIdentifier, TextDocumentItem, TextDocumentPositionParams, TextEdit,
        VersionedTextDocumentIdentifier, WorkspaceSymbolParams, WorkspaceSymbolResponse,
    };

    use crate::test_support::{
        file_uri, initialized_service, schema_dir, service, vscode_file_uri, within,
    };

    #[tokio::test]
    async fn an_imported_file_answers_completion_and_definition_across_files() {
        let dir = schema_dir("imports");
        let enums = dir.join("enums.nautilus");
        std::fs::write(&enums, "enum Role {\n  USER\n}\n").expect("write enums");
        let user = dir.join("user.nautilus");
        let user_source =
            "import \"./enums.nautilus\"\n\nmodel User {\n  id   Int  @id\n  role Role\n}\n";
        std::fs::write(&user, user_source).expect("write user");

        let (service, _socket) = service();
        let backend = service.inner();
        let uri = file_uri(&user);

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "nautilus".to_string(),
                    version: 1,
                    text: user_source.to_string(),
                },
            })
            .await;

        let state = backend.documents.get(&uri).expect("cached document");
        let workspace = state.workspace.as_ref().expect("assembled workspace");
        assert!(
            workspace.diagnostics().iter().all(|(_, d)| d.is_empty()),
            "a resolved cross-file reference is not an error: {:?}",
            workspace.diagnostics()
        );
        drop(state);

        let role_line = user_source
            .lines()
            .position(|line| line.contains("role Role"))
            .expect("role field") as u32;
        let definition = backend
            .goto_definition(GotoDefinitionParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position::new(role_line, 8),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .expect("definition result")
            .expect("definition payload");
        let tower_lsp_server::ls_types::GotoDefinitionResponse::Scalar(location) = definition
        else {
            panic!("expected a single definition location");
        };
        assert_eq!(
            location.uri,
            file_uri(&enums),
            "the definition of Role lives in the imported file"
        );
        assert_eq!(location.range.start.line, 0);

        let completion = backend
            .completion(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position::new(role_line, 7),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await
            .expect("completion result")
            .expect("completion payload");
        let tower_lsp_server::ls_types::CompletionResponse::Array(items) = completion else {
            panic!("expected completion array");
        };
        assert!(
            items.iter().any(|item| item.label == "Role"),
            "an imported enum is offered as a field type"
        );
    }

    #[tokio::test]
    async fn import_path_completion_lists_folders_and_nautilus_files() {
        let dir = schema_dir("import-path-completion");
        std::fs::create_dir(dir.join("domain")).expect("create domain");
        std::fs::write(dir.join("enums.nautilus"), "enum Role { USER }").expect("write enums");
        std::fs::write(dir.join("notes.txt"), "not a schema").expect("write notes");
        let schema = dir.join("schema.nautilus");
        let source = "import \"\"";
        std::fs::write(&schema, source).expect("write schema");

        let (service, _socket) = service();
        let backend = service.inner();
        let uri = vscode_file_uri(&schema);
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "nautilus".to_string(),
                    version: 1,
                    text: source.to_string(),
                },
            })
            .await;

        let completion = backend
            .completion(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri },
                    position: Position::new(0, 8),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await
            .expect("completion result")
            .expect("completion payload");
        let tower_lsp_server::ls_types::CompletionResponse::Array(items) = completion else {
            panic!("expected completion array");
        };

        assert!(items.iter().any(|item| {
            item.label == "domain/"
                && item.kind == Some(tower_lsp_server::ls_types::CompletionItemKind::FOLDER)
        }));
        assert!(items.iter().any(|item| {
            item.label == "enums.nautilus"
                && item.kind == Some(tower_lsp_server::ls_types::CompletionItemKind::FILE)
        }));
        assert!(!items.iter().any(|item| item.label == "notes.txt"));
    }

    #[tokio::test]
    async fn edits_that_arrive_while_diagnostics_are_sent_apply_in_order() {
        let dir = schema_dir("edit-burst");
        let schema = dir.join("schema.nautilus");
        let initial = "model Root {\n  id Int @id\n}\n";
        std::fs::write(&schema, initial).expect("write schema");

        let (service, mut socket) = initialized_service().await;
        let backend = service.inner();
        let uri = file_uri(&schema);
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "nautilus".to_string(),
                    version: 1,
                    text: initial.to_string(),
                },
            })
            .await;

        // The open's diagnostics stay unread, so the client channel is full:
        // the first edit is still sending when the others and a request arrive.
        let insert_field = |line: u32, field: &str, version: i32| DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: Some(Range::new(Position::new(line, 0), Position::new(line, 0))),
                range_length: None,
                text: format!("  {field}\n"),
            }],
        };
        let format = backend.formatting(DocumentFormattingParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            options: Default::default(),
            work_done_progress_params: Default::default(),
        });
        let read_publishes = async {
            let mut published = Vec::new();
            loop {
                let request = socket.next().await.expect("published diagnostics");
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(request.params().cloned().expect("params"))
                        .expect("diagnostic params");
                let last = params.version == Some(4);
                published.push((params.version, params.diagnostics));
                if last {
                    return published;
                }
            }
        };
        // Version 3 names an unknown type and version 4 corrects it, so the
        // analysis of version 3 is replaced before its turn to be sent.
        let correct_type = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.clone(),
                version: 4,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: Some(Range::new(Position::new(3, 9), Position::new(3, 16))),
                range_length: None,
                text: "Int".to_string(),
            }],
        };
        let ((), (), (), formatted, published) = within(async {
            tokio::join!(
                backend.did_change(insert_field(2, "first Int", 2)),
                backend.did_change(insert_field(3, "second Unknown", 3)),
                backend.did_change(correct_type),
                format,
                read_publishes,
            )
        })
        .await;

        let state = backend.documents.get(&uri).expect("cached document");
        assert_eq!(
            state.source,
            "model Root {\n  id Int @id\n  first Int\n  second Int\n}\n"
        );
        drop(state);

        let formatted = formatted.expect("formatting result").expect("edits");
        assert!(
            formatted[0].new_text.contains("second Int"),
            "a request sent after the edits sees all of them: {:?}",
            formatted[0].new_text
        );

        let published: Vec<_> = published
            .into_iter()
            .map(|(version, diagnostics)| (version, diagnostics.len()))
            .collect();
        assert_eq!(
            published,
            vec![(Some(1), 0), (Some(2), 0), (Some(4), 0)],
            "diagnostics go out in order, each tagged with the version it describes, \
             and never for a text that was already replaced"
        );
    }

    #[tokio::test]
    async fn untitled_documents_are_cached_and_serve_requests() {
        let (service, _socket) = service();
        let backend = service.inner();
        let uri = "untitled:Untitled-1"
            .parse::<tower_lsp_server::ls_types::Uri>()
            .expect("valid uri");

        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "nautilus".to_string(),
                    version: 1,
                    text: "model User {\n  role \n}\n".to_string(),
                },
            })
            .await;

        let state = backend
            .documents
            .get(&uri)
            .expect("cached untitled document");
        assert_eq!(state.source, "model User {\n  role \n}\n");
        drop(state);

        let completion = backend
            .completion(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position::new(1, 7),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await
            .expect("completion result")
            .expect("completion payload");
        let tower_lsp_server::ls_types::CompletionResponse::Array(items) = completion else {
            panic!("expected completion array");
        };
        assert!(
            items.iter().any(|item| item.label == "String"),
            "expected scalar completions for untitled document"
        );

        backend
            .did_change(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: Some(Range::new(Position::new(3, 0), Position::new(3, 0))),
                    range_length: None,
                    text: "enum Role {\n  Member\n}\n".to_string(),
                }],
            })
            .await;

        let state = backend
            .documents
            .get(&uri)
            .expect("updated untitled document remains cached");
        assert_eq!(
            state.source,
            "model User {\n  role \n}\nenum Role {\n  Member\n}\n"
        );
        drop(state);

        backend
            .did_save(DidSaveTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                text: None,
            })
            .await;

        let completion = backend
            .completion(CompletionParams {
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position::new(1, 7),
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await
            .expect("completion result after save")
            .expect("completion payload after save");
        let tower_lsp_server::ls_types::CompletionResponse::Array(items) = completion else {
            panic!("expected completion array");
        };
        assert!(
            items.iter().any(|item| item.label == "Role"),
            "expected updated completions after save fallback for untitled document"
        );
    }

    fn position(
        uri: &tower_lsp_server::ls_types::Uri,
        line: u32,
        character: u32,
    ) -> TextDocumentPositionParams {
        TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position::new(line, character),
        }
    }

    /// `enums.nautilus` with a `Role` enum, and `user.nautilus` importing it,
    /// opened under the URI spelling VS Code uses.
    async fn imported_enum_schema(
        name: &str,
    ) -> (
        tower_lsp_server::LspService<crate::backend::Backend>,
        tower_lsp_server::ls_types::Uri,
        std::path::PathBuf,
    ) {
        imported_enum_schema_with_source(name, "enum Role {\n  USER\n  ADMIN\n}\n").await
    }

    async fn imported_enum_schema_with_source(
        name: &str,
        enum_source: &str,
    ) -> (
        tower_lsp_server::LspService<crate::backend::Backend>,
        tower_lsp_server::ls_types::Uri,
        std::path::PathBuf,
    ) {
        let dir = schema_dir(name);
        let enums = dir.join("enums.nautilus");
        std::fs::write(&enums, enum_source).expect("write enums");
        let user = dir.join("user.nautilus");
        let user_source = "import \"./enums.nautilus\"\n\nmodel User {\n  id   Int  @id\n  role Role @default(USER)\n}\n";
        std::fs::write(&user, user_source).expect("write user");

        let (service, _socket) = service();
        let uri = vscode_file_uri(&user);
        service
            .inner()
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "nautilus".to_string(),
                    version: 1,
                    text: user_source.to_string(),
                },
            })
            .await;
        (service, uri, enums)
    }

    #[tokio::test]
    async fn a_refused_rename_reports_positions_in_the_original_imported_file() {
        let (service, uri, _) = imported_enum_schema_with_source(
            "rename-conflict",
            "enum Role {\n  USER\n  ADMIN\n}\n\nenum Status {\n  OPEN\n}\n",
        )
        .await;
        let error = service
            .inner()
            .rename(RenameParams {
                text_document_position: position(&uri, 4, 8),
                new_name: "Status".to_string(),
                work_done_progress_params: Default::default(),
            })
            .await
            .expect_err("duplicate declaration should refuse the rename");
        let message = error.message.as_ref();
        assert!(
            message.contains("Duplicate enum name 'Status'"),
            "{message}"
        );
        assert!(message.contains("enums.nautilus:1:6)"), "{message}");
        assert!(message.ends_with("enums.nautilus:6:6"), "{message}");
    }

    #[tokio::test]
    async fn references_and_highlights_follow_a_name_into_imported_files() {
        let (service, uri, enums) = imported_enum_schema("references").await;
        let backend = service.inner();

        let locations = backend
            .references(ReferenceParams {
                text_document_position: position(&uri, 4, 8),
                context: ReferenceContext {
                    include_declaration: true,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .expect("references result")
            .expect("references payload");
        let found: Vec<_> = locations
            .iter()
            .map(|l| (l.uri.clone(), l.range.start.line, l.range.start.character))
            .collect();
        assert_eq!(
            found,
            vec![(file_uri(&enums), 0, 5), (uri.clone(), 4, 7)],
            "the declaration in the imported file, then the field type"
        );

        let highlights = backend
            .document_highlight(DocumentHighlightParams {
                text_document_position_params: position(&uri, 4, 22),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .expect("highlight result")
            .expect("highlight payload");
        assert_eq!(highlights.len(), 1, "only the mention in this file");
        assert_eq!(highlights[0].range.start, Position::new(4, 21));
        assert_eq!(highlights[0].kind, Some(DocumentHighlightKind::READ));
    }

    #[tokio::test]
    async fn rename_edits_every_file_and_keeps_the_stored_label() {
        let (service, uri, enums) = imported_enum_schema("rename").await;
        let backend = service.inner();

        let prepared = backend
            .prepare_rename(position(&uri, 4, 23))
            .await
            .expect("prepare result")
            .expect("a variant to rename");
        let PrepareRenameResponse::RangeWithPlaceholder { range, placeholder } = prepared else {
            panic!("expected a range with a placeholder");
        };
        assert_eq!(placeholder, "USER");
        assert_eq!(
            range,
            Range::new(Position::new(4, 21), Position::new(4, 25))
        );

        let edit = backend
            .rename(RenameParams {
                text_document_position: position(&uri, 4, 23),
                new_name: "MEMBER".to_string(),
                work_done_progress_params: Default::default(),
            })
            .await
            .expect("rename result")
            .expect("workspace edit");
        let changes = edit.changes.expect("changes");
        assert_eq!(changes.len(), 2, "{changes:?}");
        assert_eq!(
            changes[&uri],
            vec![TextEdit {
                range: Range::new(Position::new(4, 21), Position::new(4, 25)),
                new_text: "MEMBER".to_string(),
            }]
        );
        assert_eq!(
            changes[&file_uri(&enums)],
            vec![TextEdit {
                range: Range::new(Position::new(1, 2), Position::new(1, 6)),
                new_text: "MEMBER @map(\"USER\")".to_string(),
            }]
        );

        let refused = backend
            .rename(RenameParams {
                text_document_position: position(&uri, 4, 8),
                new_name: "Int".to_string(),
                work_done_progress_params: Default::default(),
            })
            .await
            .expect_err("a built-in type name is refused");
        assert!(refused.message.contains("built-in"), "{refused:?}");

        let keyword = backend
            .prepare_rename(position(&uri, 2, 2))
            .await
            .expect("prepare result");
        assert_eq!(keyword, None, "the `model` keyword is not a name");

        // The imported file starts after the one importing it in the
        // assembled schema, so its offsets are not the schema's.
        let enums_uri = file_uri(&enums);
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: enums_uri.clone(),
                    language_id: "nautilus".to_string(),
                    version: 1,
                    text: "enum Role {\n  USER\n  ADMIN\n}\n".to_string(),
                },
            })
            .await;
        let prepared = backend
            .prepare_rename(position(&enums_uri, 2, 4))
            .await
            .expect("prepare result")
            .expect("a variant to rename");
        assert_eq!(
            prepared,
            PrepareRenameResponse::RangeWithPlaceholder {
                range: Range::new(Position::new(2, 2), Position::new(2, 7)),
                placeholder: "ADMIN".to_string(),
            }
        );
        let edit = backend
            .rename(RenameParams {
                text_document_position: position(&enums_uri, 2, 4),
                new_name: "OWNER".to_string(),
                work_done_progress_params: Default::default(),
            })
            .await
            .expect("rename result")
            .expect("workspace edit");
        assert_eq!(
            edit.changes.expect("changes")[&enums_uri],
            vec![TextEdit {
                range: Range::new(Position::new(2, 2), Position::new(2, 7)),
                new_text: "OWNER @map(\"ADMIN\")".to_string(),
            }]
        );
    }

    #[tokio::test]
    async fn outline_folding_and_workspace_symbols() {
        let (service, uri, enums) = imported_enum_schema("symbols").await;
        let backend = service.inner();
        backend
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: file_uri(&enums),
                    language_id: "nautilus".to_string(),
                    version: 1,
                    text: "enum Role {\n  USER\n  ADMIN\n}\n".to_string(),
                },
            })
            .await;

        let outline = backend
            .document_symbol(DocumentSymbolParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .expect("outline result")
            .expect("outline payload");
        let DocumentSymbolResponse::Nested(outline) = outline else {
            panic!("expected nested symbols");
        };
        assert_eq!(outline.len(), 1, "the import is not a symbol");
        assert_eq!(outline[0].name, "User");
        assert_eq!(outline[0].kind, SymbolKind::STRUCT);
        assert_eq!(outline[0].range.start, Position::new(2, 0));
        assert_eq!(outline[0].selection_range.start, Position::new(2, 6));
        let fields: Vec<_> = outline[0]
            .children
            .iter()
            .flatten()
            .map(|f| (f.name.as_str(), f.detail.as_deref()))
            .collect();
        assert_eq!(fields, vec![("id", Some("Int")), ("role", Some("Role"))]);

        let folds = backend
            .folding_range(FoldingRangeParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .expect("folding result")
            .expect("folding payload");
        let folds: Vec<_> = folds.iter().map(|f| (f.start_line, f.end_line)).collect();
        assert_eq!(folds, vec![(2, 4)]);

        let symbols = backend
            .symbol(WorkspaceSymbolParams {
                query: "rol".to_string(),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await
            .expect("symbol result")
            .expect("symbol payload");
        let WorkspaceSymbolResponse::Nested(symbols) = symbols else {
            panic!("expected workspace symbols");
        };
        let mut found: Vec<_> = symbols
            .iter()
            .map(|s| (s.name.as_str(), s.container_name.as_deref()))
            .collect();
        found.sort();
        assert_eq!(
            found,
            vec![("Role", None), ("role", Some("User"))],
            "each declaration once, though both files are open"
        );
    }
}
