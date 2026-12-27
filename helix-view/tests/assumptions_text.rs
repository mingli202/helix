//! Pins down hidden assumptions of `Document`. See `docs/assumptions/text.md`.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::Arc,
};

use arc_swap::ArcSwap;
use helix_core::{
    diagnostic::{DiagnosticProvider, LanguageServerId, Severity},
    syntax, Rope, Selection, Transaction,
};
use helix_lsp::{lsp, OffsetEncoding};
use helix_view::{editor::Config, Document, ViewId};

fn document(text: &str) -> Document {
    let mut doc = Document::from(
        Rope::from(text),
        None,
        Arc::new(ArcSwap::new(Arc::new(Config::default()))),
        Arc::new(ArcSwap::from_pointee(syntax::Loader::default())),
    );
    doc.set_selection(ViewId::default(), Selection::point(0));
    doc
}

// TEXT-02
#[test]
fn applying_a_stale_transaction_panics_or_edits_the_wrong_place() {
    let delete_first_two =
        |text| Transaction::change(&Rope::from(text), [(0, 2, None)].into_iter());

    let mut doc = document("abc");
    let stale = delete_first_two("abcdef");
    let result = catch_unwind(AssertUnwindSafe(|| doc.apply(&stale, ViewId::default())));
    let panic = result.unwrap_err();
    let message = panic.downcast_ref::<&str>().unwrap();
    assert!(message.contains("self.len_after == other.len"), "{message}");

    let mut doc = document("xbc");
    assert!(doc.apply(&delete_first_two("abc"), ViewId::default()));
    assert_eq!(doc.text(), "c");
}

// TEXT-13
#[test]
#[should_panic(expected = "out of range for changeset len 0")]
fn insert_at_eof_on_an_empty_transaction_panics_in_a_document() {
    let mut doc = document("abc");
    let edit = Transaction::new(doc.text()).insert_at_eof("X".into());
    doc.apply(&edit, ViewId::default());
}

// TEXT-10
#[test]
fn diagnostic_severity_filter_lets_a_missing_severity_through() {
    let config = r#"
        [[language]]
        name = "test"
        scope = "source.test"
        file-types = []
        diagnostic-severity = "error"
    "#;
    let loader = syntax::Loader::new(toml::from_str(config).unwrap()).unwrap();
    let language = loader.language_configs().next().unwrap();
    let convert = |severity| {
        let diagnostic = lsp::Diagnostic {
            severity,
            ..Default::default()
        };
        Document::lsp_diagnostic_to_diagnostic(
            &Rope::from("abc\n"),
            Some(language),
            &diagnostic,
            DiagnosticProvider::Lsp {
                server_id: LanguageServerId::default(),
                identifier: None,
            },
            OffsetEncoding::Utf8,
        )
    };

    assert!(convert(Some(lsp::DiagnosticSeverity::WARNING)).is_none());
    // BUG: `Diagnostic::severity` calls this one a warning, but the filter does not hide it.
    let kept = convert(None).unwrap();
    assert_eq!(kept.severity(), Severity::Warning);
    assert_eq!(kept.severity, None);
    assert_eq!(Severity::default(), Severity::Hint);
}
