//! A cache address for trusted, local compilation. This is not an authorization token.
//! The assigned source identifies a CL across revisions. The agent separately opts
//! into persistence and binds the address to its own deployment.
use orion_contracts::TaskSourceRef;
use sha2::{Digest, Sha256};

fn address(domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(domain);
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

pub(crate) fn for_assignment(
    environment: &str,
    source: Option<&TaskSourceRef>,
) -> Option<[u8; 32]> {
    let source = source?;
    // Older persisted CLs can omit head_revision. Never guess their identity.
    source.validate().ok()?;
    let cl = source.cl_link.as_deref()?;
    if environment.is_empty() {
        return None;
    }
    Some(address(
        b"orion/build-cl/v1",
        &[
            environment.as_bytes(),
            source.repo_path.as_bytes(),
            cl.as_bytes(),
        ],
    ))
}

pub(crate) fn for_agent(namespace: Option<&str>, scope: Option<[u8; 32]>) -> Option<[u8; 32]> {
    let namespace = namespace.filter(|n| !n.trim().is_empty())?;
    Some(address(
        b"orion/build-instance/v1",
        &[namespace.as_bytes(), &scope?],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> TaskSourceRef {
        TaskSourceRef {
            repo_path: "/project".into(),
            commit_sha: "a".repeat(40),
            cl_link: Some("cl-1".into()),
            ref_name: None,
            head_revision: Some(1),
        }
    }

    #[test]
    fn revisions_stay_local_to_the_same_review_and_deployment() {
        let mut src = source();
        let initial = for_assignment("env", Some(&src));
        assert!(initial.is_some());
        src.commit_sha = "b".repeat(64);
        src.head_revision = Some(2);
        assert_eq!(initial, for_assignment("env", Some(&src)));
        assert_ne!(initial, for_assignment("other", Some(&src)));
        src.repo_path = "/other".into();
        assert_ne!(initial, for_assignment("env", Some(&src)));
        src.repo_path = "/project".into();
        src.cl_link = Some("cl-2".into());
        assert_ne!(initial, for_assignment("env", Some(&src)));
        let local = for_agent(Some("instance"), initial);
        assert!(local.is_some());
        assert_ne!(local, for_agent(Some("other"), initial));
    }

    #[test]
    fn ambiguous_or_disabled_requests_keep_the_cold_path() {
        assert_eq!(for_assignment("env", None), None);
        let mut src = source();
        let initial = for_assignment("env", Some(&src));
        assert_eq!(for_agent(None, initial), None);
        assert_eq!(for_agent(Some(" "), initial), None);
        assert_eq!(for_agent(Some("instance"), None), None);
        assert_eq!(for_assignment("", Some(&src)), None);
        src.head_revision = None;
        assert_eq!(for_assignment("env", Some(&src)), None);
        src.cl_link = None;
        src.ref_name = Some("main".into());
        assert_eq!(for_assignment("env", Some(&src)), None);
        src = source();
        src.repo_path = "/../project".into();
        assert_eq!(for_assignment("env", Some(&src)), None);
    }
}
