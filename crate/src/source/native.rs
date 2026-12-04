//! The source constructor only the native build reads, meaning the
//! notebook reader the CLI opens an `.ipynb` through.

use ruff_notebook::Notebook;
use ruff_python_ast::PySourceType;
use ruff_python_parser::ParseError;

use super::Source;

impl Source {
    /// Builds the concatenated source of a parsed notebook, attaching its
    /// cell boundaries and each code cell's notebook position. The caller
    /// keeps `notebook` to re-emit the document after formatting.
    pub(crate) fn from_notebook(
        notebook: &Notebook,
        name: impl Into<Box<str>>,
    ) -> Result<Self, ParseError> {
        Self::build(
            notebook.source_code().to_owned(),
            name,
            PySourceType::Ipynb,
            notebook.cell_offsets().clone(),
        )
        .map(|source| source.numbered(notebook))
    }
}
