pub mod download;
pub mod registry;
pub mod zip_stream;

pub use registry::{
    ReceivedFileRecord, ResourceDescriptor, ResourceEntry, ResourceKind, ResourceRegistry,
};
