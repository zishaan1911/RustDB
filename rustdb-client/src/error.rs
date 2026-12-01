use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// The server answered with a non-2xx status.
    Server { status: u16, code: String, message: String },
    /// The request never got a usable HTTP response.
    Transport(String),
    /// The response body was not what the API contract promises.
    Decode(String),
}

impl Error {
    /// The server's error code (e.g. `TABLE_NOT_FOUND`), if this is a server error.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Server { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Server { status, code, message } => write!(f, "{code} (HTTP {status}): {message}"),
            Error::Transport(m) => write!(f, "transport error: {m}"),
            Error::Decode(m) => write!(f, "decode error: {m}"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_display() {
        let e = Error::Server { status: 404, code: "TABLE_NOT_FOUND".into(), message: "no t".into() };
        assert_eq!(e.code(), Some("TABLE_NOT_FOUND"));
        assert_eq!(e.to_string(), "TABLE_NOT_FOUND (HTTP 404): no t");
        assert_eq!(Error::Transport("x".into()).code(), None);
    }
}
