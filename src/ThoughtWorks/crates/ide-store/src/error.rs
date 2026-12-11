use ide_core::IdeError;

/// A store failure: the database could not be opened, a query failed, or stored data
/// did not decode.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Db(#[from] duckdb::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("stored value: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

impl From<StoreError> for IdeError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Invalid(m) => IdeError::invalid(m),
            StoreError::Io(e) => e.into(),
            other => IdeError::internal(other.to_string()),
        }
    }
}
