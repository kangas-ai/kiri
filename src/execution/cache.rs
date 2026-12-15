//! AC is an explicit client decision. ExecuteResponse.cached_result describes only a submitted RPC.
use super::{
    stream::{self, Completion, Spec},
    wire, IO_LIMIT,
};
use crate::{
    remote::{MissingRead, Remote},
    Blob,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::Path,
};
use tokio::time::timeout;

pub(super) trait Store {
    async fn get(&self, action: &Blob) -> Result<Option<wire::ActionResult>>;
    async fn usable(&self, out: &Blob) -> Result<bool>;
}

pub(super) struct View<'a> {
    pub cas: &'a Remote,
    pub final_path: Option<&'a Path>,
}
impl View<'_> {
    async fn missing(&self, out: &Blob) -> Result<bool> {
        let requested = BTreeSet::from([out.clone()]);
        let missing = timeout(IO_LIMIT, self.cas.missing(&requested))
            .await
            .context("CAS probe deadline")??;
        Ok(missing == requested) // Remote rejects any duplicate or unsolicited digest.
    }
}
impl Store for View<'_> {
    async fn get(&self, action: &Blob) -> Result<Option<wire::ActionResult>> {
        timeout(IO_LIMIT, self.cas.get_executable_action(action))
            .await
            .context("action cache deadline")?
    }
    async fn usable(&self, out: &Blob) -> Result<bool> {
        if self.missing(out).await? {
            return Ok(false);
        }
        if let Some(path) = self.final_path {
            let dest = BTreeMap::from([(out.clone(), path.to_owned())]);
            // A validated per-item NotFound can race the probe. Never reinterpret corruption,
            // an RPC-level error, or a denial as authority to execute.
            if let Err(err) = timeout(IO_LIMIT, self.cas.fetch(&dest))
                .await
                .context("CAS read deadline")?
            {
                return after_read_error(out, err, self.missing(out)).await;
            }
        }
        Ok(true)
    }
}

// Keep the confirmation lazy: an ambiguous read failure must not trigger another CAS RPC.
async fn after_read_error(
    out: &Blob,
    err: anyhow::Error,
    missing: impl Future<Output = Result<bool>>,
) -> Result<bool> {
    if err
        .downcast_ref::<MissingRead>()
        .is_some_and(|e| &e.0 == out)
        && missing.await?
    {
        return Ok(false);
    }
    Err(err)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Lookup {
    Bypassed,
    Hit,
    Miss,
    Evicted,
}
#[derive(Serialize)]
pub(super) struct Evidence {
    pub client_ac: Lookup,
    pub server_cached_result: Option<bool>,
    pub skip_cache_lookup: Option<bool>,
    pub operation_name_sha256: Option<String>,
    pub wait_calls: u32,
}
impl Evidence {
    pub fn outcome(&self) -> &'static str {
        match self.server_cached_result {
            None => "client-ac-hit",
            Some(true) => "server-cache-hit",
            Some(false) => "reported-execution",
        }
    }
}

/// FnOnce bounds admission to one Execute per resolution. Scheduler recovery has
/// its own budget and bypasses AC when regenerating an evicted producer.
pub(super) async fn resolve<'a, F, Fut>(
    store: &impl Store,
    action: &Blob,
    mut spec: Spec<'a>,
    submit: F,
) -> Result<(Blob, Evidence)>
where
    F: FnOnce(Spec<'a>) -> Fut,
    Fut: Future<Output = Result<Completion>>,
{
    let lookup = if spec.skip {
        Lookup::Bypassed
    } else {
        match store.get(action).await? {
            None => Lookup::Miss, // Only an authenticated GetActionResult NOT_FOUND maps to None.
            Some(result) => {
                let output = stream::verified(result, spec)?;
                if store.usable(&output).await? {
                    return Ok((
                        output,
                        Evidence {
                            client_ac: Lookup::Hit,
                            server_cached_result: None,
                            skip_cache_lookup: None,
                            operation_name_sha256: None,
                            wait_calls: 0,
                        },
                    ));
                }
                spec.skip = true; // Confirmed missing payload; don't ask Execute to reuse the stale result.
                Lookup::Evicted
            }
        }
    };
    let done = submit(spec).await?;
    ensure!(!spec.skip || !done.cached, "forced action reported cached");
    Ok((
        done.output,
        Evidence {
            client_ac: lookup,
            server_cached_result: Some(done.cached),
            skip_cache_lookup: Some(spec.skip),
            operation_name_sha256: Some(done.name_digest.hash),
            wait_calls: done.waits,
        },
    ))
}

#[cfg(test)]
mod tests;
