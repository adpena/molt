mod cause_text;
mod cli_args;
mod client;
mod config;
#[cfg(molt_backend_daemon)]
mod daemon;
mod emit;
mod image;
mod input;
mod io_limits;
mod memory_guard;
#[cfg(feature = "native-backend")]
mod native_artifact;
#[cfg(feature = "native-backend")]
mod native_batch;
#[cfg(feature = "native-backend")]
pub(crate) mod origin;
mod owner_scans;
pub(crate) use owner_scans::{run_corpus, run_image};
#[cfg(feature = "native-backend")]
pub(crate) mod prepare_jit;
pub(crate) mod protocol;
pub(crate) mod resources;
mod schedule;
#[cfg(feature = "native-backend")]
mod shared_stdlib_cache;
mod stdio;
mod stdlib_members_generated;
mod syntax_facts;

#[cfg(test)]
#[path = "../../build_support/source_publication_inputs.rs"]
mod source_publication_inputs;

const SOURCE_PUBLICATION_PRODUCER: &str = env!("MOLT_DISCOVERY_PRODUCER");

pub(crate) use cli_args::*;
#[cfg(all(test, molt_backend_daemon))]
pub(crate) use config::{BACKEND_DAEMON_PROTOCOL_VERSION, MIB};
#[cfg(all(test, feature = "native-backend"))]
pub(crate) use config::{
    DEFAULT_BACKEND_BATCH_OP_BUDGET, DEFAULT_BACKEND_BATCH_SIZE, DEFAULT_STDLIB_BATCH_SIZE,
};
#[cfg(molt_backend_daemon)]
pub(crate) use daemon::*;
pub(crate) use emit::*;
pub(crate) use input::*;
#[cfg(test)]
pub(crate) use io_limits::*;
pub(crate) use io_limits::{read_bounded_request_bytes, stdin_request_limit_bytes};
pub(crate) use memory_guard::*;
#[cfg(feature = "native-backend")]
pub(crate) use native_artifact::{NativeArtifactKind, shared_stdlib_archive_path_from_env};
#[cfg(feature = "native-backend")]
pub(crate) use native_batch::*;
pub(crate) use resources::BackendResources;
pub(crate) use schedule::{Ended, fail_build, run_build, run_library};
#[cfg(all(feature = "native-backend", test))]
pub(crate) use shared_stdlib_cache::*;
pub(crate) use stdio::run_stdio;
use stdio::serve_protocol_syntax_facts;

#[cfg(feature = "native-backend")]
mod job_response;
#[cfg(feature = "native-backend")]
mod native_job;
#[cfg(feature = "native-backend")]
mod prepared_link;
