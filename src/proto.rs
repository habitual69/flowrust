//! `flow_api.v1` protobuf messages and gRPC `TranscriptionService` client.

use prost::Message;
use std::collections::HashMap;
use tonic::client::Grpc;
use tonic::codec::ProstCodec;
use tonic::codegen::http::uri::PathAndQuery;
use tonic::transport::Channel;

#[derive(Clone, PartialEq, Message)]
pub struct Version {
    #[prost(uint32, tag = "1")]
    pub major: u32,
    #[prost(uint32, tag = "2")]
    pub minor: u32,
    #[prost(uint32, tag = "3")]
    pub patch: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Client {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(int32, tag = "2")]
    pub platform: i32, // 2 = WIN32
    #[prost(message, optional, tag = "3")]
    pub version: Option<Version>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Metadata {
    #[prost(string, tag = "1")]
    pub user_id: String,
    #[prost(string, tag = "2")]
    pub session_id: String,
    #[prost(string, tag = "3")]
    pub request_id: String,
    #[prost(int32, tag = "4")]
    pub audio_encoding: i32, // 1 = WAV, 2 = OPUS
    #[prost(int32, tag = "5")]
    pub environment: i32, // 1 = PRODUCTION
    #[prost(message, optional, tag = "6")]
    pub client: Option<Client>,
    #[prost(bool, tag = "7")]
    pub debug: bool,
    #[prost(string, tag = "8")]
    pub referral_code: String,
    #[prost(bool, tag = "9")]
    pub always_wait_scribe: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct User {
    #[prost(string, tag = "1")]
    pub first_name: String,
    #[prost(string, tag = "2")]
    pub last_name: String,
    #[prost(string, tag = "3")]
    pub email: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct StaticVocabulary {
    #[prost(string, repeated, tag = "1")]
    pub dictionary_personal: Vec<String>,
    #[prost(string, repeated, tag = "2")]
    pub dictionary_team: Vec<String>,
    #[prost(string, repeated, tag = "3")]
    pub dictionary_personal_starred: Vec<String>,
    #[prost(string, repeated, tag = "4")]
    pub dictionary_team_starred: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Replacements {
    #[prost(map = "string, string", tag = "1")]
    pub replacements_personal: HashMap<String, String>,
    #[prost(map = "string, string", tag = "2")]
    pub replacements_team: HashMap<String, String>,
    #[prost(map = "string, string", tag = "3")]
    pub snippets_personal: HashMap<String, String>,
    #[prost(map = "string, string", tag = "4")]
    pub snippets_team: HashMap<String, String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GeneralWritingStyle {
    #[prost(int32, tag = "1")]
    pub other: i32,
    #[prost(int32, tag = "2")]
    pub personal: i32,
    #[prost(int32, tag = "3")]
    pub work: i32,
    #[prost(int32, tag = "4")]
    pub email: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct TaggingStyle {
    #[prost(bool, optional, tag = "1")]
    pub slack: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SignatureStyle {
    #[prost(int32, tag = "1")]
    pub flow_signature_prefix: i32,
    #[prost(bool, optional, tag = "2")]
    pub flow_signature_hyperlink: Option<bool>,
    #[prost(bool, optional, tag = "3")]
    pub sign_emails: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
pub struct StyleConfig {
    #[prost(message, optional, tag = "1")]
    pub general_style: Option<GeneralWritingStyle>,
    #[prost(int32, tag = "2")]
    pub override_style: i32,
    #[prost(message, optional, tag = "3")]
    pub tagging: Option<TaggingStyle>,
    #[prost(message, optional, tag = "4")]
    pub signature: Option<SignatureStyle>,
    #[prost(int32, tag = "5")]
    pub editing_strength: i32, // 1 = VERBATIM, 2 = LIGHT, 3 = MEDIUM
}

#[derive(Clone, PartialEq, Message)]
pub struct Preferences {
    #[prost(message, optional, tag = "1")]
    pub user: Option<User>,
    #[prost(int32, repeated, packed = "true", tag = "2")]
    pub language: Vec<i32>,
    #[prost(message, optional, tag = "3")]
    pub vocabulary: Option<StaticVocabulary>,
    #[prost(message, optional, tag = "4")]
    pub replacements: Option<Replacements>,
    #[prost(message, optional, tag = "5")]
    pub style_config: Option<StyleConfig>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Text {
    #[prost(string, tag = "1")]
    pub content: String,
    #[prost(uint32, tag = "2")]
    pub num_tokens: u32,
    #[prost(int32, repeated, packed = "true", tag = "3")]
    pub languages: Vec<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Progress {
    #[prost(message, optional, tag = "1")]
    pub transcriber: Option<prost_types::Duration>,
    #[prost(bool, tag = "2")]
    pub transcriber_finished: bool,
    #[prost(message, optional, tag = "3")]
    pub formatter: Option<prost_types::Duration>,
    #[prost(bool, tag = "4")]
    pub formatter_finished: bool,
    #[prost(bool, tag = "5")]
    pub post_processing_finished: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct State {
    #[prost(message, optional, tag = "1")]
    pub progress: Option<Progress>,
    #[prost(message, optional, tag = "2")]
    pub raw_text: Option<Text>,
    #[prost(message, optional, tag = "3")]
    pub formatted_text: Option<Text>,
    #[prost(int32, tag = "4")]
    pub confidence: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Init {
    #[prost(message, optional, tag = "1")]
    pub metadata: Option<Metadata>,
    #[prost(message, optional, tag = "2")]
    pub preferences: Option<Preferences>,
    #[prost(message, optional, tag = "3")]
    pub state: Option<State>,
}

#[derive(Clone, PartialEq, Message)]
pub struct App {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub bundle_id: String,
    #[prost(string, tag = "3")]
    pub url: String,
    #[prost(int32, tag = "4")]
    pub r#type: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Context {
    #[prost(message, optional, tag = "1")]
    pub app: Option<App>,
    #[prost(string, tag = "4")]
    pub user_identifier: String,
    #[prost(string, tag = "5")]
    pub content_text: String,
    #[prost(string, tag = "6")]
    pub content_html: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct AudioPackets {
    #[prost(bytes = "vec", repeated, tag = "1")]
    pub items: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AudioFile {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum AudioOneof {
    #[prost(message, tag = "1")]
    AudioPackets(AudioPackets),
    #[prost(message, tag = "2")]
    AudioFile(AudioFile),
}

#[derive(Clone, PartialEq, Message)]
pub struct Payload {
    #[prost(oneof = "AudioOneof", tags = "1, 2")]
    pub audio: Option<AudioOneof>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Request {
    #[prost(message, optional, tag = "1")]
    pub init: Option<Init>,
    #[prost(message, optional, tag = "2")]
    pub context: Option<Context>,
    #[prost(message, optional, tag = "3")]
    pub payload: Option<Payload>,
    #[prost(int32, tag = "4")]
    pub commit: i32, // 0 = UNSPECIFIED, 1 = TRUE, 2 = FALSE
}

#[derive(Clone, PartialEq, Message)]
pub struct Transcription {
    #[prost(string, tag = "1")]
    pub html: String,
    #[prost(string, tag = "2")]
    pub plaintext: String,
    #[prost(uint32, tag = "3")]
    pub num_tokens: u32,
    #[prost(int32, repeated, packed = "true", tag = "4")]
    pub languages: Vec<i32>,
    #[prost(float, tag = "5")]
    pub confidence: f32,
}

#[derive(Clone, PartialEq, Message)]
pub struct ResponseTime {
    #[prost(message, optional, tag = "1")]
    pub transcribe: Option<prost_types::Duration>,
    #[prost(message, optional, tag = "2")]
    pub transcribe_overhead: Option<prost_types::Duration>,
    #[prost(message, optional, tag = "3")]
    pub format: Option<prost_types::Duration>,
    #[prost(message, optional, tag = "4")]
    pub format_overhead: Option<prost_types::Duration>,
    #[prost(message, optional, tag = "5")]
    pub post_process: Option<prost_types::Duration>,
    #[prost(message, optional, tag = "6")]
    pub total: Option<prost_types::Duration>,
}

#[derive(Clone, PartialEq, Message)]
pub struct TranscriptionResult {
    #[prost(message, optional, tag = "1")]
    pub output: Option<Transcription>,
    #[prost(message, optional, tag = "2")]
    pub audio_duration: Option<prost_types::Duration>,
    #[prost(message, optional, tag = "3")]
    pub response_time: Option<ResponseTime>,
    #[prost(int32, tag = "4")]
    pub signature_status: i32,
    #[prost(int32, tag = "5")]
    pub status: i32, // 1 = FORMATTED, 2 = ERROR, 3 = RAW_TRANSCRIPT
    #[prost(string, tag = "7")]
    pub transcript_origin: String,
    #[prost(string, tag = "8")]
    pub server_address: String,
    #[prost(string, tag = "9")]
    pub format_skip_reason: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct Heartbeat {
    #[prost(float, tag = "1")]
    pub audio_received_seconds: f32,
    #[prost(bool, tag = "2")]
    pub commit_ack: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct Response {
    #[prost(message, optional, tag = "1")]
    pub result: Option<TranscriptionResult>,
    #[prost(message, optional, tag = "2")]
    pub state: Option<State>,
    #[prost(message, repeated, tag = "3")]
    pub all_states: Vec<State>,
    #[prost(message, optional, tag = "4")]
    pub heartbeat: Option<Heartbeat>,
}

pub fn language_code_to_enum(code: &str) -> i32 {
    match code.trim().to_lowercase().as_str() {
        "en" | "en-us" => 1,
        "en-gb" | "en-uk" => 2,
        "zh" | "zh-cn" => 3,
        "zh-tw" => 4,
        "de" => 5,
        "es" => 6,
        "ru" => 7,
        "ko" => 8,
        "fr" => 9,
        "ja" => 10,
        "pt" => 11,
        "tr" => 12,
        "pl" => 13,
        "ca" => 14,
        "nl" => 15,
        "ar" => 16,
        "sv" => 17,
        "it" => 18,
        "id" => 19,
        "hi" => 20,
        "fi" => 22,
        "vi" => 23,
        "he" => 24,
        "uk" => 25,
        "el" => 26,
        "ms" => 27,
        "cs" => 28,
        "ro" => 29,
        "da" => 30,
        "hu" => 31,
        "ta" => 32,
        "no" => 33,
        "th" => 34,
        "ur" => 35,
        "hr" => 36,
        "bg" => 37,
        "lt" => 38,
        "sr" => 48,
        "bn" => 47,
        _ => 0,
    }
}

pub async fn open_transcribe_stream(
    channel: Channel,
    request_stream: impl tokio_stream::Stream<Item = Request> + Send + 'static,
    access_token: &str,
    disable_formatting: bool,
) -> Result<tonic::Response<tonic::Streaming<Response>>, tonic::Status> {
    let mut grpc = Grpc::new(channel);
    grpc.ready()
        .await
        .map_err(|e| tonic::Status::unavailable(format!("gRPC channel not ready: {e}")))?;

    let mut req = tonic::Request::new(request_stream);
    let bearer: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
        format!("Bearer {access_token}")
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("Invalid bearer token metadata"))?;
    req.metadata_mut().insert("authorization", bearer);
    req.metadata_mut().insert(
        "disable-formatting",
        if disable_formatting { "true" } else { "false" }
            .parse()
            .unwrap(),
    );

    let codec = ProstCodec::<Request, Response>::default();
    let path = PathAndQuery::from_static("/flow_api.v1.TranscriptionService/TranscribeStream");
    grpc.streaming(req, path, codec).await
}
