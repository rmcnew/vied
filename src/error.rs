//! The crate-level error type (AGENTS §6.1).
//!
//! Each module defines its own error enum; [`Error`] joins them with `#[from]` conversions, so
//! that `?` works across module boundaries while each error keeps its structure and source.

/// Any error from vied.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Starting the application failed.
    #[error(transparent)]
    App(#[from] crate::app::AppError),
    /// An environment operation failed.
    #[error(transparent)]
    Env(#[from] crate::env::EnvError),
    /// Loading a file failed.
    #[error(transparent)]
    Load(#[from] crate::files::LoadError),
    /// The configuration is invalid.
    #[error(transparent)]
    Config(#[from] crate::config::ConfigError),
    /// A text coordinate is out of range.
    #[error(transparent)]
    Text(#[from] crate::core::text::TextError),
    /// An option name or value is invalid.
    #[error(transparent)]
    Option(#[from] crate::core::options::OptionError),
    /// An ex command failed.
    #[error(transparent)]
    Ex(#[from] crate::core::ex::ExError),
    /// Key notation is invalid.
    #[error(transparent)]
    KeyNotation(#[from] crate::core::keymap::KeyNotationError),
    /// A path is invalid.
    #[error(transparent)]
    Path(#[from] crate::core::location::PathError),
    /// A user, host, or container name is invalid.
    #[error(transparent)]
    Name(#[from] crate::core::location::NameError),
    /// A change does not fit the text it is applied to.
    #[error(transparent)]
    Change(#[from] crate::core::text::ChangeError),
    /// A motion failed.
    #[error(transparent)]
    Motion(#[from] crate::core::edit::motion::MotionError),
    /// A text object was not found.
    #[error(transparent)]
    Object(#[from] crate::core::edit::textobj::ObjectError),
    /// The change list has no entry in the direction asked for.
    #[error(transparent)]
    ChangeList(#[from] crate::core::marks::ChangeListError),
    /// A file's bytes could not be decoded.
    #[error(transparent)]
    Decode(#[from] crate::files::DecodeError),
    /// A character cannot be written in the file's encoding.
    #[error(transparent)]
    Unencodable(#[from] crate::files::Unencodable),
    /// The system clipboard failed.
    #[error(transparent)]
    Clipboard(#[from] crate::clipboard::ClipboardError),
    /// Crash-recovery data could not be read or written.
    #[error(transparent)]
    Persist(#[from] crate::persist::PersistError),
    /// The state file could not be read or written.
    #[error(transparent)]
    State(#[from] crate::persist::StateError),
    /// A crash-recovery file is malformed.
    #[error(transparent)]
    Format(#[from] crate::persist::format::FormatError),
    /// An undo file could not be written or used.
    #[error(transparent)]
    UndoFile(#[from] crate::persist::undo::UndoFileError),
    /// The connection to a language server failed.
    #[error(transparent)]
    Rpc(#[from] crate::lsp::jsonrpc::RpcError),
    /// A position from a language server does not fit the text.
    #[error(transparent)]
    LspPosition(#[from] crate::core::lsp::position::PositionError),
    /// A window could not be split, closed, or moved.
    #[error(transparent)]
    Layout(#[from] crate::core::layout::LayoutError),
    /// A grammar cannot be used for syntax highlighting.
    #[error(transparent)]
    Syntax(#[from] crate::core::syntax::SyntaxError),
    /// A parse stopped or its grammar cannot be used.
    #[error(transparent)]
    Parse(#[from] crate::core::syntax::ParseError),
    /// A theme was not found or is invalid.
    #[error(transparent)]
    Theme(#[from] crate::core::theme::ThemeError),
    /// A quickfix command could not do what it was asked.
    #[error(transparent)]
    Quickfix(#[from] crate::core::quickfix::QuickfixError),
    /// An error format is invalid or unknown.
    #[error(transparent)]
    ErrorFormat(#[from] crate::core::quickfix::format::FormatError),
    /// Buffers could not be compared.
    #[error(transparent)]
    Diff(#[from] crate::core::diff::DiffError),
    /// An item of 'diffopt' is not accepted.
    #[error(transparent)]
    DiffOpt(#[from] crate::core::diff::DiffOptError),
    /// `git` gave no answer, or one vied cannot read.
    #[error(transparent)]
    Git(#[from] crate::core::git::GitError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_errors_convert_with_their_message() {
        let object = crate::core::edit::textobj::ObjectError;
        let message = object.to_string();
        let error: Error = object.into();
        assert_eq!(error.to_string(), message);
        let decode = crate::files::DecodeError::UnknownEncoding("x");
        let message = decode.to_string();
        let error = Error::from(decode);
        assert!(matches!(error, Error::Decode(_)));
        assert_eq!(error.to_string(), message);
    }
}
