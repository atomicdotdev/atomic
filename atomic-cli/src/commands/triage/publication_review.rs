//! Read historical signed review artifacts for inspection/graph export only.
use crate::error::{CliError, CliResult};
use atomic_canonical::publication_review::PublicationReview;
use std::{io::Read, path::Path};

fn invalid(error: impl std::fmt::Display) -> CliError {
    CliError::InvalidArgument {
        message: error.to_string(),
    }
}

pub(crate) fn read(path: &Path) -> CliResult<PublicationReview> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((atomic_canonical::publication_review::MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > atomic_canonical::publication_review::MAX_BYTES {
        return Err(invalid("review exceeds 1 MiB"));
    }
    let value = atomic_canonical::jcs::admit_document(&bytes).map_err(invalid)?;
    let document = value.get("document").unwrap_or(&value);
    PublicationReview::parse(&serde_json::to_vec(document).map_err(invalid)?).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn historical_review_file_admission_rejects_ambiguous_or_oversized_json() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review.json");
        std::fs::write(&file, br#"{"schema":"x","schema":"y"}"#).unwrap();
        assert!(read(&file).is_err());
        std::fs::write(
            &file,
            vec![b' '; atomic_canonical::publication_review::MAX_BYTES + 1],
        )
        .unwrap();
        assert!(read(&file).is_err());
    }
}
