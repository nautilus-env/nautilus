//! What the server advertises to the editor at `initialize`.

use tower_lsp_server::ls_types::{
    ClientCapabilities, CompletionOptions, FoldingRangeProviderCapability, HoverProviderCapability,
    OneOf, RenameOptions, SaveOptions, SemanticTokenType, SemanticTokensFullOptions,
    SemanticTokensLegend, SemanticTokensOptions, SemanticTokensServerCapabilities,
    ServerCapabilities, TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextDocumentSyncSaveOptions,
};

/// The capabilities of [`crate::backend::Backend`] for a client that declared
/// `client`.
///
/// Saves carry the text so that a document reanalysed on save does not depend
/// on the cache, and the trigger characters cover attributes, attribute
/// arguments, and both separators of an import path. Rename is prepared only
/// for a client that says it can ask, as the protocol requires.
pub(crate) fn server_capabilities(client: &ClientCapabilities) -> ServerCapabilities {
    let prepares_rename = client
        .text_document
        .as_ref()
        .and_then(|text| text.rename.as_ref())
        .and_then(|rename| rename.prepare_support)
        .unwrap_or(false);

    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::INCREMENTAL),
                save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions {
                    include_text: Some(true),
                })),
                ..Default::default()
            },
        )),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![
                "@".to_string(),
                "=".to_string(),
                "\"".to_string(),
                "/".to_string(),
                "\\".to_string(),
            ]),
            ..Default::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        rename_provider: Some(if prepares_rename {
            OneOf::Right(RenameOptions {
                prepare_provider: Some(true),
                work_done_progress_options: Default::default(),
            })
        } else {
            OneOf::Left(true)
        }),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        document_formatting_provider: Some(OneOf::Left(true)),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: vec![
                        SemanticTokenType::from("nautilusModel"),
                        SemanticTokenType::from("nautilusEnum"),
                        SemanticTokenType::from("nautilusCompositeType"),
                    ],
                    token_modifiers: vec![],
                },
                full: Some(SemanticTokensFullOptions::Bool(true)),
                ..Default::default()
            },
        )),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::server_capabilities;
    use tower_lsp_server::ls_types::{
        ClientCapabilities, OneOf, RenameClientCapabilities, TextDocumentClientCapabilities,
    };

    #[test]
    fn server_capabilities_match_documented_triggers_and_formatting() {
        let caps = server_capabilities(&ClientCapabilities::default());
        let completion = caps.completion_provider.expect("completion provider");
        let triggers = completion.trigger_characters.expect("trigger characters");
        assert_eq!(triggers, vec!["@", "=", "\"", "/", "\\"]);
        let sync = caps.text_document_sync.expect("text sync");
        let tower_lsp_server::ls_types::TextDocumentSyncCapability::Options(sync) = sync else {
            panic!("expected text sync options");
        };
        assert_eq!(
            sync.change,
            Some(tower_lsp_server::ls_types::TextDocumentSyncKind::INCREMENTAL)
        );
        assert_eq!(
            caps.document_formatting_provider,
            Some(tower_lsp_server::ls_types::OneOf::Left(true))
        );
    }

    #[test]
    fn rename_is_prepared_only_for_a_client_that_supports_it() {
        let plain = server_capabilities(&ClientCapabilities::default());
        assert_eq!(plain.rename_provider, Some(OneOf::Left(true)));

        let preparing = ClientCapabilities {
            text_document: Some(TextDocumentClientCapabilities {
                rename: Some(RenameClientCapabilities {
                    prepare_support: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let Some(OneOf::Right(options)) = server_capabilities(&preparing).rename_provider else {
            panic!("expected rename options");
        };
        assert_eq!(options.prepare_provider, Some(true));
    }
}
