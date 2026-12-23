mod brackets;
mod folding;
mod highlight;
mod lsp;
#[cfg(test)]
mod tests;

pub(crate) use brackets::{cursor_touches_bracket, matching_bracket_pair};
pub(crate) use highlight::{highlight_code_block, highlighter_factory};
#[cfg(test)]
pub(crate) use lsp::format_hover;
pub(crate) use lsp::{
    WorkspaceLanguageProvider, fuzzy_completion_highlights, show_document_handler,
};
