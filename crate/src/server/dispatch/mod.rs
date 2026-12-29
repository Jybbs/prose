//! Protocol handshake and the synchronous message loop that routes
//! requests and notifications to the formatting and diagnostic passes.

use anyhow::Context;
use lsp_server::{Connection, Message, Request, RequestId};
use lsp_types::{
    ClientCapabilities, DidChangeWatchedFilesRegistrationOptions, FileSystemWatcher, GlobPattern,
    InitializeParams, InitializeResult, Registration, RegistrationParams, ServerInfo,
    notification::{DidChangeWatchedFiles, Exit, Notification as NotificationTrait},
    request::{RegisterCapability, Request as RequestTrait},
};
use ruff_source_file::PositionEncoding;

use super::{capabilities, config_cache::ConfigCache, documents::DocumentStore, notices::Notices};
use crate::config::config_rel_paths;

mod notifications;
mod requests;

use notifications::handle_notification;
use requests::handle_request;

/// Sends one message to the client, contextualizing a closed channel.
pub(super) fn send(connection: &Connection, message: Message) -> anyhow::Result<()> {
    connection
        .sender
        .send(message)
        .context("sending message to client")
}

/// Sends one request to the client under `id`, contextualizing a closed
/// channel.
pub(super) fn send_request<P: serde::Serialize>(
    connection: &Connection,
    id: RequestId,
    method: &str,
    params: P,
) -> anyhow::Result<()> {
    send(
        connection,
        Message::Request(Request::new(id, method.to_owned(), params)),
    )
}

/// Completes the `initialize` handshake, negotiating position encoding
/// from the client's capabilities before advertising the server's, then
/// runs the message loop until shutdown.
///
/// Takes `connection` by value so its sender drops when the loop
/// returns. The stdio writer thread runs until every sender drops, so a
/// surviving borrow would deadlock the caller's `io_threads.join()`.
pub(super) fn serve(connection: Connection) -> anyhow::Result<()> {
    let (id, params) = connection
        .initialize_start()
        .context("starting language-server handshake")?;
    let params: InitializeParams =
        serde_json::from_value(params).context("decoding initialize params")?;
    let encoding = capabilities::negotiate_encoding(&params.capabilities);
    let result = InitializeResult {
        capabilities: capabilities::server_capabilities(encoding),
        server_info: Some(ServerInfo {
            name: "prose".to_owned(),
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        }),
    };
    let result = serde_json::to_value(result).context("encoding server capabilities")?;
    connection
        .initialize_finish(id, result)
        .context("finishing language-server handshake")?;
    let registration = register_config_watchers(&connection, &params.capabilities)?;
    main_loop(
        &connection,
        encoding,
        ConfigCache::new(registration),
        Notices::new(capabilities::shows_documents(&params.capabilities)),
    );
    Ok(())
}

/// Reads each message until the client requests shutdown or sends a bare
/// `exit`. A malformed message is logged and dropped, leaving the session
/// running.
fn main_loop(
    connection: &Connection,
    encoding: PositionEncoding,
    mut configs: ConfigCache,
    mut notices: Notices,
) {
    let mut documents = DocumentStore::default();
    for message in &connection.receiver {
        match message {
            Message::Notification(notification) => {
                if notification.method == Exit::METHOD {
                    return;
                }
                if let Err(err) = handle_notification(
                    connection,
                    &mut documents,
                    &mut configs,
                    notification,
                    encoding,
                ) {
                    eprintln!("prose server: dropped notification: {err:#}");
                }
            }
            Message::Request(request) => match connection.handle_shutdown(&request) {
                Ok(true) => return,
                Ok(false) => {
                    if let Err(err) = handle_request(
                        connection,
                        &documents,
                        &mut configs,
                        &mut notices,
                        request,
                        encoding,
                    ) {
                        eprintln!("prose server: request failed: {err:#}");
                    }
                }
                Err(err) => {
                    eprintln!("prose server: shutdown handshake failed: {err}");
                    return;
                }
            },
            Message::Response(response) => {
                configs.answered(&response);
                if let Err(err) = notices.answered(connection, &response) {
                    eprintln!("prose server: dropped response: {err:#}");
                }
            }
        }
    }
}

/// Registers a `workspace/didChangeWatchedFiles` watcher for Prose's config
/// files when the client supports dynamic registration, so editing any of
/// them refreshes every open buffer. Clients without dynamic registration
/// still pick up config changes on the next edit.
fn register_config_watchers(
    connection: &Connection,
    capabilities: &ClientCapabilities,
) -> anyhow::Result<Option<RequestId>> {
    let supported = capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.did_change_watched_files.as_ref())
        .and_then(|watched| watched.dynamic_registration)
        == Some(true);
    if !supported {
        return Ok(None);
    }
    let options = DidChangeWatchedFilesRegistrationOptions {
        watchers: config_rel_paths()
            .into_iter()
            .map(|path| FileSystemWatcher {
                glob_pattern: GlobPattern::String(format!("**/{path}")),
                kind: None,
            })
            .collect(),
    };
    let params = RegistrationParams {
        registrations: vec![Registration {
            id: "prose-config-watch".to_owned(),
            method: DidChangeWatchedFiles::METHOD.to_owned(),
            register_options: Some(
                serde_json::to_value(options).context("encoding watcher registration")?,
            ),
        }],
    };
    let id = RequestId::from("prose/register-config-watch".to_owned());
    send_request(connection, id.clone(), RegisterCapability::METHOD, params)?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::thread;

    use lsp_server::{ErrorCode, Notification, RequestId, Response};
    use lsp_types::{
        DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
        DocumentFormattingParams, FormattingOptions, HoverParams, InitializeParams,
        InitializeResult, InitializedParams, Position, PublishDiagnosticsParams,
        TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
        TextDocumentPositionParams, TextEdit, Uri, VersionedTextDocumentIdentifier,
        WorkDoneProgressParams,
        notification::{
            DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
            Initialized, PublishDiagnostics,
        },
        request::{Formatting, HoverRequest, Initialize, Shutdown},
    };
    use rstest::rstest;
    use serde::Serialize;
    use serde_json::Value;

    use super::*;
    use crate::{server, testing::BARE_IMPORT_LINT};

    fn uri() -> Uri {
        server::uri("file:///module.py")
    }

    fn note<P: Serialize>(method: &str, params: P) -> Message {
        Message::Notification(Notification::new(method.to_owned(), params))
    }

    fn req<P: Serialize>(id: i32, method: &str, params: P) -> Message {
        Message::Request(Request::new(RequestId::from(id), method.to_owned(), params))
    }

    fn recv(client: &Connection) -> Message {
        client
            .receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server replies within the timeout")
    }

    /// The next message from the server, which is a response.
    fn response(client: &Connection) -> Response {
        let Message::Response(response) = recv(client) else {
            panic!("expected a response");
        };
        response
    }

    /// A formatting request for the document at `uri`.
    fn formatting_message(uri: Uri) -> Message {
        req(
            2,
            Formatting::METHOD,
            DocumentFormattingParams {
                text_document: TextDocumentIdentifier { uri },
                options: FormattingOptions::default(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            },
        )
    }

    /// Drives initialize + initialized against `client`, returning the
    /// decoded capabilities so each test starts from a live session.
    fn handshake(client: &Connection) -> InitializeResult {
        client
            .sender
            .send(req(1, Initialize::METHOD, InitializeParams::default()))
            .expect("send initialize");
        let Message::Response(init) = recv(client) else {
            panic!("expected initialize response");
        };
        let result = serde_json::from_value(init.response_result.expect("initialize result"))
            .expect("decodes");
        client
            .sender
            .send(note(Initialized::METHOD, InitializedParams {}))
            .expect("send initialized");
        result
    }

    /// Spawns a server over an in-memory connection and drives the
    /// handshake, returning the client, its join handle, and the decoded
    /// capabilities.
    fn boot() -> (
        Connection,
        thread::JoinHandle<anyhow::Result<()>>,
        InitializeResult,
    ) {
        let (server, client) = Connection::memory();
        let handle = thread::spawn(move || serve(server));
        let capabilities = handshake(&client);
        (client, handle, capabilities)
    }

    /// Sends shutdown + exit and joins the server thread cleanly.
    fn teardown(client: &Connection, handle: thread::JoinHandle<anyhow::Result<()>>) {
        client
            .sender
            .send(req(3, Shutdown::METHOD, ()))
            .expect("send shutdown");
        let _ = recv(client);
        client
            .sender
            .send(note(Exit::METHOD, ()))
            .expect("send exit");
        handle
            .join()
            .expect("server thread joins")
            .expect("serve succeeds");
    }

    fn did_open(client: &Connection, text: &str) {
        did_open_at(client, uri(), text);
    }

    fn did_open_at(client: &Connection, uri: Uri, text: &str) {
        client
            .sender
            .send(note(
                DidOpenTextDocument::METHOD,
                DidOpenTextDocumentParams {
                    text_document: TextDocumentItem {
                        uri,
                        language_id: "python".to_owned(),
                        version: 1,
                        text: text.to_owned(),
                    },
                },
            ))
            .expect("send didOpen");
    }

    fn formatting_request(client: &Connection, uri: Uri) -> Vec<TextEdit> {
        client
            .sender
            .send(formatting_message(uri))
            .expect("send formatting");
        let response = response(client);
        serde_json::from_value::<Option<Vec<TextEdit>>>(
            response.response_result.expect("formatting result"),
        )
        .expect("decodes")
        .unwrap_or_default()
    }

    fn published(client: &Connection) -> PublishDiagnosticsParams {
        let Message::Notification(notification) = recv(client) else {
            panic!("expected publishDiagnostics");
        };
        assert_eq!(notification.method, PublishDiagnostics::METHOD);
        serde_json::from_value(notification.params).expect("decodes")
    }

    #[test]
    fn bare_exit_without_shutdown_ends_the_loop() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(note(Exit::METHOD, ()))
            .expect("send exit");
        handle
            .join()
            .expect("server thread joins")
            .expect("serve returns Ok on bare exit");
    }

    #[test]
    fn did_change_republishes_against_the_new_text() {
        let (client, handle, _) = boot();
        did_open(&client, "x = 1\n");
        assert!(published(&client).diagnostics.is_empty());
        client
            .sender
            .send(note(
                DidChangeTextDocument::METHOD,
                DidChangeTextDocumentParams {
                    text_document: VersionedTextDocumentIdentifier {
                        uri: uri(),
                        version: 2,
                    },
                    content_changes: vec![TextDocumentContentChangeEvent {
                        range: None,
                        range_length: None,
                        text: BARE_IMPORT_LINT.to_owned(),
                    }],
                },
            ))
            .expect("send didChange");
        assert_eq!(published(&client).diagnostics.len(), 1);
        teardown(&client, handle);
    }

    #[test]
    fn did_close_clears_published_diagnostics() {
        let (client, handle, _) = boot();
        did_open(&client, BARE_IMPORT_LINT);
        let _ = published(&client);
        client
            .sender
            .send(note(
                DidCloseTextDocument::METHOD,
                DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri: uri() },
                },
            ))
            .expect("send didClose");
        assert!(published(&client).diagnostics.is_empty());
        teardown(&client, handle);
    }

    #[test]
    fn did_open_publishes_a_lint_diagnostic() {
        let (client, handle, _) = boot();
        did_open(&client, BARE_IMPORT_LINT);
        let params = published(&client);
        assert_eq!(params.diagnostics.len(), 1);
        assert_eq!(params.diagnostics[0].source.as_deref(), Some("prose"));
        teardown(&client, handle);
    }

    #[test]
    fn dynamic_registration_capable_client_gets_a_watcher_registration() {
        let (server, client) = Connection::memory();
        let handle = thread::spawn(move || serve(server));
        client
            .sender
            .send(req(
                1,
                Initialize::METHOD,
                serde_json::json!({
                    "capabilities": {
                        "workspace": {
                            "didChangeWatchedFiles": { "dynamicRegistration": true }
                        }
                    }
                }),
            ))
            .expect("send initialize");
        let Message::Response(_) = recv(&client) else {
            panic!("expected initialize response");
        };
        client
            .sender
            .send(note(Initialized::METHOD, InitializedParams {}))
            .expect("send initialized");
        let Message::Request(registration) = recv(&client) else {
            panic!("expected registerCapability request");
        };
        assert_eq!(registration.method, RegisterCapability::METHOD);
        let params: RegistrationParams = serde_json::from_value(registration.params.clone())
            .expect("decodes registration params");
        let options: DidChangeWatchedFilesRegistrationOptions = serde_json::from_value(
            params.registrations[0]
                .register_options
                .clone()
                .expect("watcher options"),
        )
        .expect("decodes watcher options");
        let globs: Vec<String> = options
            .watchers
            .into_iter()
            .map(|watcher| match watcher.glob_pattern {
                GlobPattern::String(glob) => glob,
                GlobPattern::Relative(_) => unreachable!("prose registers string globs"),
            })
            .collect();
        assert!(globs.contains(&"**/prose.toml".to_owned()));
        assert!(globs.contains(&"**/.config/prose.toml".to_owned()));
        assert!(globs.contains(&"**/pyproject.toml".to_owned()));
        client
            .sender
            .send(Message::Response(Response::new_ok(
                registration.id,
                serde_json::Value::Null,
            )))
            .expect("ack registration");
        client
            .sender
            .send(note(Exit::METHOD, ()))
            .expect("send exit");
        handle
            .join()
            .expect("server thread joins")
            .expect("serve returns Ok");
    }

    #[test]
    fn formatting_an_untracked_document_returns_no_edits() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(formatting_message(uri()))
            .expect("send formatting");
        let response = response(&client);
        assert_matches!(response.response_result, Ok(Value::Null));
        teardown(&client, handle);
    }

    #[rstest]
    #[case("import os\n\nvalue = os\n", None)]
    #[case("alpha = 1\nb = 22\n", Some("alpha = 1"))]
    fn formatting_matches_the_buffer_state(#[case] source: &str, #[case] expected: Option<&str>) {
        let (client, handle, _) = boot();
        did_open(&client, source);
        let _ = published(&client);
        let edits = formatting_request(&client, uri());
        match expected {
            None => assert!(edits.is_empty(), "formatted buffer needs no edits"),
            Some(needle) => {
                assert_eq!(edits.len(), 1);
                assert!(edits[0].new_text.contains(needle));
            }
        }
        teardown(&client, handle);
    }

    #[test]
    fn invalid_config_publishes_an_error_and_withholds_edits_until_repaired() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("module.py");
        let uri = crate::file_uri::from_path(&path.display().to_string());
        crate::testing::write_prose_toml(dir.path(), "code-line-length = = 20");
        let (client, handle, _) = boot();
        client.sender.send(note(DidOpenTextDocument::METHOD, serde_json::json!({
            "textDocument": {"uri": uri, "text": "a = 1\nlong_name = 2\n", "languageId": "python", "version": 1}
        }))).expect("open");
        let diagnostics = published(&client).diagnostics;
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].severity,
            Some(lsp_types::DiagnosticSeverity::ERROR)
        );
        assert!(diagnostics[0].message.contains("code-line-length"));
        let format = || {
            client.sender.send(req(2, Formatting::METHOD, serde_json::json!({
                "textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}
            }))).expect("format");
            response(&client).response_result
        };
        assert!(
            format()
                .expect_err("no edits")
                .message
                .contains("code-line-length")
        );
        fs_err::remove_file(dir.path().join("prose.toml")).expect("remove broken config");
        assert!(format().expect("defaults").is_array());
        teardown(&client, handle);
    }

    #[test]
    fn initialize_advertises_the_formatting_provider() {
        let (client, handle, result) = boot();
        assert!(result.capabilities.document_formatting_provider.is_some());
        teardown(&client, handle);
    }

    #[test]
    fn loop_returns_ok_when_the_client_disconnects() {
        let (client, handle, _) = boot();
        drop(client);
        handle
            .join()
            .expect("server thread joins")
            .expect("serve returns Ok on disconnect");
    }

    #[test]
    fn malformed_notification_is_dropped_and_server_survives() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(note(
                DidOpenTextDocument::METHOD,
                serde_json::json!({ "bogus": true }),
            ))
            .expect("send malformed didOpen");
        did_open(&client, BARE_IMPORT_LINT);
        assert_eq!(published(&client).diagnostics.len(), 1);
        teardown(&client, handle);
    }

    #[test]
    fn malformed_request_receives_invalid_params() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(req(
                2,
                Formatting::METHOD,
                serde_json::json!({ "bogus": true }),
            ))
            .expect("send malformed formatting");
        let response = response(&client);
        assert_eq!(
            response.response_result.expect_err("error").code,
            ErrorCode::InvalidParams as i32
        );
        teardown(&client, handle);
    }

    #[test]
    fn malformed_watched_files_notification_is_dropped_and_server_survives() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(note(
                DidChangeWatchedFiles::METHOD,
                serde_json::json!({ "bogus": true }),
            ))
            .expect("send malformed didChangeWatchedFiles");
        did_open(&client, BARE_IMPORT_LINT);
        assert_eq!(published(&client).diagnostics.len(), 1);
        teardown(&client, handle);
    }

    #[test]
    fn non_exit_after_shutdown_ends_the_session_cleanly() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(req(3, Shutdown::METHOD, ()))
            .expect("send shutdown");
        client
            .sender
            .send(note(DidSaveTextDocument::METHOD, serde_json::json!({})))
            .expect("send a non-exit message");
        handle
            .join()
            .expect("server thread joins")
            .expect("serve returns Ok despite the protocol violation");
    }

    #[test]
    fn published_diagnostics_carry_the_document_version() {
        let (client, handle, _) = boot();
        did_open(&client, BARE_IMPORT_LINT);
        assert_eq!(published(&client).version, Some(1));
        teardown(&client, handle);
    }

    #[test]
    fn unknown_notification_is_ignored() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(note(DidSaveTextDocument::METHOD, serde_json::json!({})))
            .expect("send unknown notification");
        did_open(&client, BARE_IMPORT_LINT);
        assert_eq!(published(&client).diagnostics.len(), 1);
        teardown(&client, handle);
    }

    #[test]
    fn unsupported_request_receives_method_not_found() {
        let (client, handle, _) = boot();
        client
            .sender
            .send(req(
                2,
                HoverRequest::METHOD,
                HoverParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri: uri() },
                        position: Position::default(),
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            ))
            .expect("send hover");
        let response = response(&client);
        assert_eq!(
            response.response_result.expect_err("error").code,
            ErrorCode::MethodNotFound as i32
        );
        teardown(&client, handle);
    }

    /// Opens a package `__init__`, a module, and an unsaved buffer over
    /// one text, then a second scheme naming the same path over another.
    #[rstest]
    #[case::a_module_file("memfs:///pkg/__init__.py", "memfs:///pkg/module.py")]
    #[case::a_stub_file("memfs:///pkg/__init__.pyi", "memfs:///pkg/module.pyi")]
    #[case::an_encoded_path("memfs:///my%20pkg/__init__%2Epy", "memfs:///my%20pkg/module%2Epy")]
    fn virtual_documents_format_under_their_own_paths(#[case] package: &str, #[case] module: &str) {
        let export = "from .api import Widget\n\nvalue = 1\n";
        let elsewhere = package.replace("memfs:", "vscode-vfs:");
        let (client, handle, _) = boot();
        let open = |document: &str, text: &str| {
            did_open_at(&client, server::uri(document), text);
            let params = published(&client);
            assert_eq!(params.uri, server::uri(document));
            let slug = Some(lsp_types::NumberOrString::String(
                "prune-inert-imports".to_owned(),
            ));
            params
                .diagnostics
                .into_iter()
                .filter(|diagnostic| diagnostic.code == slug)
                .map(|diagnostic| diagnostic.severity)
                .collect::<Vec<_>>()
        };
        let formatted = |document: &str| formatting_request(&client, server::uri(document));
        let warned = vec![Some(lsp_types::DiagnosticSeverity::WARNING)];

        assert_eq!(open(package, export), warned);
        assert_ne!(open(module, export), warned);
        assert_ne!(open("untitled:Untitled-1", export), warned);
        assert!(open(&elsewhere, "value = 2\n").is_empty());

        assert!(formatted(package).is_empty());
        assert!(formatted(&elsewhere).is_empty());
        for document in [module, "untitled:Untitled-1"] {
            assert_matches!(
                formatted(document).as_slice(),
                [edit] if edit.new_text == "value = 1\n"
            );
        }
        teardown(&client, handle);
    }

    #[test]
    fn watched_file_change_republishes_open_documents() {
        let (client, handle, _) = boot();
        did_open(&client, BARE_IMPORT_LINT);
        assert_eq!(published(&client).diagnostics.len(), 1);
        client
            .sender
            .send(note(
                DidChangeWatchedFiles::METHOD,
                serde_json::json!({ "changes": [] }),
            ))
            .expect("send didChangeWatchedFiles");
        assert_eq!(published(&client).diagnostics.len(), 1);
        teardown(&client, handle);
    }
}
