//! What `record` and `revise` tell the user about a change they wrote
//! without a signature. A signature is never dropped silently: the service
//! layer's response, or the local body's outcome, says which changes carry
//! none, and this renders that.

use atomic_core::types::Hash;
use atomic_repository::record::UnsignedReason;

use crate::output::print_warning;

/// A change is unsigned because no identity on this host could sign it.
fn no_signing_identity(verb: &str) {
    print_warning(&format!(
        "No signing identity available — {verb} change UNSIGNED. Others cannot verify \
         authorship. Run `atomic identity new` and `atomic identity default <name>` to \
         enable signing."
    ));
}

/// `atomic record` wrote its change unsigned.
pub(crate) fn warn_unsigned_record() {
    no_signing_identity("recording");
}

/// `atomic revise` wrote changes without a signature.
///
/// `revised` is why the revised change itself is unsigned, or `None` when it
/// is signed; `author` is how its header names its author. Every hash in
/// `re_recorded` is a change re-applied above it that was rewritten, and so
/// lost the signature of the change it replaces.
pub(crate) fn warn_unsigned_revisions(
    revised: Option<UnsignedReason>,
    author: Option<&str>,
    re_recorded: &[Hash],
) {
    match revised {
        Some(UnsignedReason::AuthorKeyUnavailable) => print_warning(&format!(
            "The revised change keeps {} as its author, but this host holds no key for \
             that identity — revising change UNSIGNED. Others cannot verify authorship. \
             Atomic signs a change only as the identity whose key its author claims.",
            author.unwrap_or("its original author")
        )),
        Some(UnsignedReason::NoSigningIdentity) => no_signing_identity("revising"),
        None => {}
    }
    if !re_recorded.is_empty() {
        print_warning(&format!(
            "{} re-applied {} re-recorded UNSIGNED: no identity on this host can sign as \
             their author.",
            re_recorded.len(),
            if re_recorded.len() == 1 {
                "change was"
            } else {
                "changes were"
            }
        ));
        for hash in re_recorded {
            println!("  {}", crate::commands::format_hash(hash, false));
        }
    }
}
