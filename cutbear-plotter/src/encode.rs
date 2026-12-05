//! Cutter job encoding, re-exported from `cutbear-core`.

pub use cutbear_core::{
    CutJob, Protocol, ProtocolError, encode_job, encode_job_chunks, encode_protocol,
    encode_protocol_chunks, send_job,
};
