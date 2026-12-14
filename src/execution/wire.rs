//! Execution-only REAPI v2.2 subset. Never serialize the storage recipe index as one of these actions.
use crate::proto::{Digest, Status};
use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub(super) struct Node {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub digest: Option<Digest>,
}
// FileNode (non-executable, no node properties) and DirectoryNode share these two fields.
#[derive(Clone, PartialEq, Message)]
pub(super) struct Directory {
    #[prost(message, repeated, tag = "1")]
    pub files: Vec<Node>,
    #[prost(message, repeated, tag = "2")]
    pub directories: Vec<Node>,
}
#[derive(Clone, PartialEq, Message, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Property {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub value: String,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Platform {
    #[prost(message, repeated, tag = "1")]
    pub properties: Vec<Property>,
}
impl Platform {
    pub fn sdk(digest: &str) -> Self {
        Self {
            properties: vec![Property {
                name: "kiri-sdk-sha256".into(),
                value: digest.into(),
            }],
        }
    }
    pub fn oci(image: &str) -> Self {
        Self {
            properties: vec![Property {
                name: "container-image".into(),
                value: image.into(),
            }],
        }
    }
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Duration {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Action {
    #[prost(message, optional, tag = "1")]
    pub command_digest: Option<Digest>,
    #[prost(message, optional, tag = "2")]
    pub input_root_digest: Option<Digest>,
    #[prost(message, optional, tag = "6")]
    pub timeout: Option<Duration>,
    #[prost(message, optional, tag = "10")]
    pub platform: Option<Platform>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Execute {
    #[prost(string, tag = "1")]
    pub instance_name: String,
    #[prost(bool, tag = "3")]
    pub skip_cache_lookup: bool,
    #[prost(message, optional, tag = "6")]
    pub action_digest: Option<Digest>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Wait {
    #[prost(string, tag = "1")]
    pub name: String,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Any {
    #[prost(string, tag = "1")]
    pub type_url: String,
    #[prost(bytes = "vec", tag = "2")]
    pub value: Vec<u8>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Operation {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub metadata: Option<Any>,
    #[prost(bool, tag = "3")]
    pub done: bool,
    #[prost(message, optional, tag = "4")]
    pub error: Option<Status>,
    #[prost(message, optional, tag = "5")]
    pub response: Option<Any>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct OperationMetadata {
    #[prost(message, optional, tag = "2")]
    pub action_digest: Option<Digest>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct ExecuteResponse {
    #[prost(message, optional, tag = "1")]
    pub result: Option<ActionResult>,
    #[prost(bool, tag = "2")]
    pub cached_result: bool,
    #[prost(message, optional, tag = "3")]
    pub status: Option<ExecutionStatus>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct ExecutionStatus {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(message, repeated, tag = "3")]
    pub details: Vec<Any>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct PreconditionFailure {
    #[prost(message, repeated, tag = "1")]
    pub violations: Vec<Violation>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Violation {
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(string, tag = "2")]
    pub subject: String,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct Marker {}
#[derive(Clone, PartialEq, Message)]
pub(super) struct ActionResult {
    #[prost(message, repeated, tag = "2")]
    pub files: Vec<OutputFile>,
    #[prost(message, repeated, tag = "3")]
    pub directories: Vec<Marker>,
    #[prost(int32, tag = "4")]
    pub exit_code: i32,
    #[prost(message, repeated, tag = "10")]
    pub file_links: Vec<Marker>,
    #[prost(message, repeated, tag = "11")]
    pub directory_links: Vec<Marker>,
    #[prost(message, repeated, tag = "12")]
    pub links: Vec<Marker>,
}
#[derive(Clone, PartialEq, Message)]
pub(super) struct OutputFile {
    #[prost(string, tag = "1")]
    pub path: String,
    #[prost(message, optional, tag = "2")]
    pub digest: Option<Digest>,
    #[prost(bool, tag = "4")]
    pub is_executable: bool,
    #[prost(bytes = "vec", tag = "5")]
    pub contents: Vec<u8>,
}
