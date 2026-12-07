//! `POST /v1/profile` (docs/api.md, Profile): the owner's library, read, kept and queued for
//! the community sync as `profile load` does with a file. A profile kept asks for the
//! scores' rebuild, which runs on `serve`'s scores thread, not this one, and rebuilds only
//! if what the score reads from the profile changed; the reply doesn't wait for it
//! (ADRs 0024, 0025, 0026).

use config::Config;
use features::clock::Clock;
use features::profile;
use features::rescore::Requests;
use serde_json::{Map, json};

use crate::body::internal;
use crate::reply::{Refusal, Reply};

/// Keeps the profile in `body` on `clock`'s day, asks `rescore` for a rebuild, and answers
/// with what queueing it did. The server has already capped the body at `profile::MAX_BYTES`.
pub(crate) fn answer(
    body: &[u8],
    config: &Config,
    clock: &dyn Clock,
    rescore: &Requests,
) -> Result<Reply, Refusal> {
    let profile =
        profile::parse(body).map_err(|refused| Refusal::BadRequest(refused.to_string()))?;
    // Queue, keep, then ask for the rebuild: a request that fails leaves no kept profile and
    // no rebuild asked for. A keep that fails only in syncing the directory after the
    // rename has kept the profile, so it asks for the rebuild and is still answered as the
    // failure it is.
    let queued = profile::queue(&profile, config).map_err(internal)?;
    if let Err(error) = profile::keep(&profile, &config.data_dir, clock.now()) {
        if error.is_kept() {
            rescore.request();
        }
        return Err(internal(error));
    }
    rescore.request();
    let mut reply = Map::new();
    reply.insert("albums".to_string(), json!(queued.albums));
    reply.insert("with_release_id".to_string(), json!(queued.with_id));
    reply.insert("queued".to_string(), json!(queued.added));
    Ok(Reply::ok(reply))
}
