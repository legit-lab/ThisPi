#[cfg(feature = "compatibility")]
pub(crate) use pi_js::{HostValue, JsError as HostError};

#[cfg(not(feature = "compatibility"))]
mod native {
    use serde_json::Value;

    #[derive(Clone)]
    pub(crate) enum HostValue {
        Json(Value),
        Undefined,
    }

    impl HostValue {
        pub(crate) fn into_json(self) -> Value {
            match self {
                Self::Json(value) => value,
                Self::Undefined => Value::Null,
            }
        }

        pub(crate) fn as_str(&self) -> Option<&str> {
            match self {
                Self::Json(value) => value.as_str(),
                Self::Undefined => None,
            }
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("{message}")]
    pub(crate) struct HostError {
        pub(crate) message: String,
        pub(crate) stack: Option<String>,
    }

    impl HostError {
        pub(crate) fn new(message: impl Into<String>) -> Self {
            Self { message: message.into(), stack: None }
        }

        pub(crate) fn type_error(message: impl Into<String>) -> Self {
            Self::new(message)
        }
    }
}

#[cfg(not(feature = "compatibility"))]
pub(crate) use native::{HostError, HostValue};

pub(crate) fn io_message(error: &std::io::Error, syscall: &str, path: Option<&str>) -> String {
    #[cfg(feature = "compatibility")]
    {
        HostError::from_io(error, syscall, path).message
    }
    #[cfg(not(feature = "compatibility"))]
    {
        use std::io::ErrorKind;
        let text = match error.kind() {
            ErrorKind::NotFound => "ENOENT: no such file or directory",
            ErrorKind::PermissionDenied => "EACCES: permission denied",
            ErrorKind::AlreadyExists => "EEXIST: file already exists",
            ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory",
            ErrorKind::NotADirectory => "ENOTDIR: not a directory",
            ErrorKind::DirectoryNotEmpty => "ENOTEMPTY: directory not empty",
            _ => return format!("{error}, {syscall}{}", io_path(path)),
        };
        format!("{text}, {syscall}{}", io_path(path))
    }
}

#[cfg(not(feature = "compatibility"))]
fn io_path(path: Option<&str>) -> String {
    path.map_or_else(String::new, |path| format!(" '{path}'"))
}
