//! Opt-in App Privacy publication through the owner's existing Apple web session
//! (`asc web privacy`, ASC CLI 7.16.0). Biner never deletes privacy declarations.
use super::{Change, Session, evidence};
use crate::{
    metadata::{Target, stale},
    operation::{Failed, Outcome},
    plan,
};
use serde_json::Value;

/// The approved App Privacy reads and writes. Implementations allow nothing else.
pub(crate) trait Web {
    fn read(&mut self, args: &[&str]) -> Outcome<Value>;
    /// One approved write; a lost reply is resolved by read-back, never replayed.
    fn write(&mut self, args: &[&str]) -> Outcome<Value>;
    /// Stages the declaration and returns the file path the session may read.
    fn stage(&mut self, bytes: &[u8]) -> Outcome<String>;
}

pub(in crate::metadata) const SELECTOR: &str = "app-privacy";

fn pull(web: &mut dyn Web, app: &str, team: &str) -> Outcome<(Value, bool)> {
    let pulled = web.read(&[
        "web",
        "privacy",
        "pull",
        "--app",
        app,
        "--public-provider-id",
        team,
        "--output",
        "json",
    ])?;
    if pulled["appId"] != app {
        return Err(evidence());
    }
    if pulled["unrepresentableCount"].as_u64() != Some(0) {
        return Err(Failed::blocked(
            "app_privacy_unrepresentable",
            "Resolve UNKNOWN_OR_MISSING App Privacy entries in App Store Connect, then plan again.",
        ));
    }
    let state = &pulled["publishState"];
    let published = state["published"] == true && state["publishedKnown"] == true;
    Ok((pulled, published))
}

/// The single publish change that makes ASC match `declaration`, or `None` when it already does.
pub(in crate::metadata) fn discover(
    web: &mut dyn Web,
    target: &Target,
    declaration: &[u8],
) -> Outcome<Option<Change>> {
    let (app, team) = (target.app.as_str(), target.team.as_str());
    let (pulled, published) = pull(web, app, team)?;
    let file = web.stage(declaration)?;
    let planned = web.read(&[
        "web",
        "privacy",
        "plan",
        "--app",
        app,
        "--file",
        &file,
        "--public-provider-id",
        team,
        "--output",
        "json",
    ])?;
    let (Some(adds), Some(deletes)) = (planned["adds"].as_array(), planned["deletes"].as_array())
    else {
        return Err(evidence());
    };
    if planned["appId"] != app {
        return Err(evidence());
    }
    if planned["staleTokens"]
        .as_array()
        .is_some_and(|tokens| !tokens.is_empty())
    {
        return Err(Failed::blocked(
            "app_privacy_stale_tokens",
            "Replace App Privacy tokens Apple no longer lists, then plan again.",
        ));
    }
    if !deletes.is_empty() {
        return Err(Failed::blocked(
            "app_privacy_deletes",
            "ASC lists App Privacy tuples that APP_PRIVACY.json omits. Review them in App Store Connect; Biner never deletes privacy declarations.",
        ));
    }
    if adds.is_empty() && published {
        return Ok(None);
    }
    let mut change = Change::new(
        "publish",
        SELECTOR.into(),
        app,
        None,
        &(&pulled["declaration"], published),
        &(plan::hash(declaration), true),
        &[if adds.is_empty() { "publish" } else { "apply" }],
    )?;
    change.fields = if adds.is_empty() {
        vec!["published".into()]
    } else {
        vec!["dataUsages".into(), "published".into()]
    };
    Ok(Some(change))
}

/// Applies (when needed) and publishes the approved declaration, then reads it back once.
pub(super) fn execute(
    session: &Session<'_>,
    web: &mut dyn Web,
    change: &Change,
) -> Outcome<Vec<String>> {
    let declaration = session
        .input
        .privacy
        .as_deref()
        .ok_or_else(plan::unresolved)?;
    let target = session.target;
    let (app, team) = (target.app.as_str(), target.team.as_str());
    // The approved digest covers the remote state observed at plan time.
    if discover(web, target, declaration)?.is_none_or(|current| {
        current.before_sha256 != change.before_sha256
            || current.after_sha256 != change.after_sha256
            || current.args != change.args
    }) {
        return Err(stale());
    }
    session.deadline.left()?;
    let intent = plan::intent(
        session.host,
        session.root,
        &format!("metadata:{app}:{app}:{SELECTOR}"),
        &(target, change),
    )?;
    if change.args.first().map(String::as_str) == Some("apply") {
        let file = web.stage(declaration)?;
        let _reply = web.write(&[
            "web",
            "privacy",
            "apply",
            "--app",
            app,
            "--file",
            &file,
            "--public-provider-id",
            team,
            "--output",
            "json",
        ]);
    }
    let (_, published) = pull(web, app, team).map_err(|_| plan::unresolved())?;
    if !published {
        let _reply = web.write(&[
            "web",
            "privacy",
            "publish",
            "--app",
            app,
            "--confirm",
            "--public-provider-id",
            team,
            "--output",
            "json",
        ]);
    }
    if !matches!(discover(web, target, declaration), Ok(None)) {
        return Err(plan::unresolved());
    }
    intent.finish(&(SELECTOR, &change.after_sha256))?;
    Ok(vec![app.to_owned()])
}
