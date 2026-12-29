//! Classified service errors (no request or response content).

#[derive(Debug, Clone)]
pub struct HttpError {
    pub kind: String, // network | timeout | auth | rate | http | notFound | badUrl | parse | refused | internal
    pub status: u16,
    pub retry_after: f64,
    pub detail: String,
    pub conn: String,
}

impl HttpError {
    pub fn new(kind: impl Into<String>) -> Self {
        HttpError {
            kind: kind.into(),
            status: 0,
            retry_after: 0.0,
            detail: String::new(),
            conn: String::new(),
        }
    }

    pub fn with_status(kind: impl Into<String>, status: u16, detail: String) -> Self {
        HttpError {
            kind: kind.into(),
            status,
            retry_after: 0.0,
            detail,
            conn: String::new(),
        }
    }

    pub fn with_conn(mut self, conn: impl Into<String>) -> Self {
        self.conn = conn.into();
        self
    }

    pub fn with_retry_after(mut self, ra: f64) -> Self {
        self.retry_after = ra;
        self
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.kind)
    }
}

impl std::error::Error for HttpError {}
