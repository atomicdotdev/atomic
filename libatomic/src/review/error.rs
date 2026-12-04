use thiserror::Error;

pub type ReviewResult<T> = Result<T, ReviewError>;

#[derive(Debug, Error)]
pub enum ReviewError {
    #[error("{message}")]
    InvalidArgument { message: String },
    #[error("{0}")]
    Repository(#[from] atomic_repository::RepositoryError),
    #[error("Change not found: {hash}")]
    ChangeNotFound { hash: String },
    #[error("{0}")]
    Internal(#[from] anyhow::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}
