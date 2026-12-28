//! 听写表单转换、返回格式、身份隔离与错误交付测试

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::SystemTime;

use axum::{
    body::{Body, Bytes, to_bytes},
    http::{Request, StatusCode, header::CONTENT_TYPE},
};
use futures::{StreamExt, future::BoxFuture};
use gateway_core::engine::execution::{
    AuthenticatedClient, ClientAuthenticationError, ExecutionRequestMetadata, ExecutionService,
    ExecutionSession, StartExecution, StartProviderExecution, StartedExecution,
};
use gateway_core::engine::middleware::{
    FrozenMiddlewarePlan, MiddlewareContext, MiddlewareError, MiddlewareMount, MiddlewareNext,
    MiddlewarePlan, MiddlewareRequest, MiddlewareResponse,
};
use gateway_core::engine::{CoordinatedEvent, EngineError, ModelRequestId};
use gateway_core::error::{GatewayError, GatewayErrorKind};
use gateway_core::event::{ProtocolWireEvent, ProviderEvent, ProviderResponseHeader};
use gateway_core::operation::{
    HttpUpload, HttpUploadError, HttpUploadFrame, Operation, OperationKind,
};
use gateway_core::routing::extensions::{ExtensionSetId, ExtensionSetLease, ExtensionSetReference};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{api_router, authenticated_client, authenticated_client_for_provider_with_limit};

const PATH: &str = "/v1/audio/transcriptions";
const KEY: &str = "sk_transcription_test";

#[derive(Clone, Default)]
struct Capture {
    captured: Arc<Mutex<Option<StartProviderExecution>>>,
    response_json: Option<Bytes>,
    limit: Option<usize>,
    middleware: Option<FrozenMiddlewarePlan>,
    inspect_upload: Option<fn(HttpUpload) -> BoxFuture<'static, ()>>,
}

impl Capture {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn with_json(body: Bytes) -> Arc<Self> {
        Arc::new(Self {
            response_json: Some(body),
            ..Self::default()
        })
    }

    fn operation(&self) -> Option<(Operation, ExecutionRequestMetadata)> {
        let captured = self.captured.lock().expect("capture").take()?;
        Some((captured.operation, captured.metadata))
    }
}

impl ExecutionService for Capture {
    fn authenticate(
        &self,
        plaintext: &str,
    ) -> Result<AuthenticatedClient, ClientAuthenticationError> {
        if plaintext != KEY {
            return Err(ClientAuthenticationError::InvalidKey);
        }
        let client = if let Some(limit) = self.limit {
            authenticated_client_for_provider_with_limit(KEY, "openai", limit)
        } else {
            authenticated_client(KEY)
        };
        Ok(client)
    }

    fn middleware_plan(
        &self,
        _prepared: &gateway_core::engine::execution::PreparedRootExecution,
    ) -> Option<FrozenMiddlewarePlan> {
        self.middleware.clone()
    }

    fn public_models(&self, _: &AuthenticatedClient) -> Vec<gateway_core::routing::PublicModelId> {
        Vec::new()
    }

    fn contains_public_model(
        &self,
        _: &AuthenticatedClient,
        _: &gateway_core::routing::PublicModelId,
    ) -> bool {
        false
    }

    fn start(&self, _: StartExecution) -> BoxFuture<'_, Result<StartedExecution, GatewayError>> {
        Box::pin(async {
            Err(GatewayError::new(
                GatewayErrorKind::Internal,
                "transcription test must not start a generate request",
            ))
        })
    }

    fn start_provider_endpoint(
        &self,
        request: StartProviderExecution,
    ) -> BoxFuture<'_, Result<StartedExecution, GatewayError>> {
        let upload = self.inspect_upload.and_then(|inspect| {
            let Operation::ProviderHttp(http) = &request.operation else {
                return None;
            };
            http.payload().upload().cloned().map(|u| (inspect, u))
        });
        *self.captured.lock().expect("capture") = Some(request);
        let response_json = self.response_json.clone();
        Box::pin(async move {
            if let Some((inspect, upload)) = upload {
                inspect(upload).await;
            }
            if let Some(body) = response_json {
                return Ok(StartedExecution {
                    request_id: ModelRequestId::new("req_transcription").unwrap(),
                    created_at: SystemTime::now(),
                    stream: false,
                    session: Box::new(JsonSession {
                        body,
                        finalized: AtomicBool::new(false),
                    }),
                });
            }
            Err(GatewayError::new(
                GatewayErrorKind::Internal,
                "transcription test captured the provider endpoint request",
            ))
        })
    }
}

struct JsonSession {
    body: Bytes,
    finalized: AtomicBool,
}

impl ExecutionSession for JsonSession {
    fn next_event(&mut self) -> BoxFuture<'_, Result<Option<CoordinatedEvent>, EngineError>> {
        Box::pin(async { unreachable!("transcription is buffered") })
    }

    fn collect_uncommitted(&mut self) -> BoxFuture<'_, Result<Vec<ProviderEvent>, EngineError>> {
        let body = self.body.clone();
        Box::pin(async move {
            Ok(vec![ProviderEvent::wire(
                ProtocolWireEvent::raw_json("openai", body).unwrap(),
            )])
        })
    }

    fn response_headers(&self) -> &[ProviderResponseHeader] {
        &[]
    }

    fn response_status_code(&self) -> Option<u16> {
        Some(200)
    }

    fn commit_downstream(&mut self, _: Option<u16>) -> BoxFuture<'_, Result<(), EngineError>> {
        Box::pin(async move {
            self.finalized.store(true, Ordering::Release);
            Ok(())
        })
    }

    fn is_finalized(&self) -> bool {
        self.finalized.load(Ordering::Acquire)
    }

    fn record_client_status(&mut self, _: u16) -> BoxFuture<'_, Result<(), EngineError>> {
        Box::pin(async { Ok(()) })
    }

    fn cancel(&self) {
        self.finalized.store(true, Ordering::Release);
    }

    fn detach_finalize(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move { self.cancel() })
    }
}

#[derive(Debug)]
struct ScopedMiddleware {
    mount: MiddlewareMount,
    endpoints: Mutex<Vec<String>>,
    check_form: bool,
}

impl ScopedMiddleware {
    fn frozen(self: &Arc<Self>) -> FrozenMiddlewarePlan {
        struct ReadyLease;
        impl ExtensionSetLease for ReadyLease {
            fn is_ready(&self) -> bool {
                true
            }
        }
        FrozenMiddlewarePlan::new(
            self.clone(),
            ExtensionSetReference::new(
                ExtensionSetId::new("transcription-middleware".to_owned()).unwrap(),
                Arc::new(ReadyLease),
            ),
        )
    }
}

impl MiddlewarePlan for ScopedMiddleware {
    fn matches_request(&self, context: &MiddlewareContext) -> bool {
        context.mount() == self.mount
    }

    fn has_outbound(&self, context: &MiddlewareContext) -> bool {
        self.mount == MiddlewareMount::Outbound && context.mount() == MiddlewareMount::Outbound
    }

    fn handle(
        &self,
        context: MiddlewareContext,
        request: MiddlewareRequest,
        next: MiddlewareNext,
    ) -> BoxFuture<'static, Result<MiddlewareResponse, MiddlewareError>> {
        assert_eq!(context.mount(), MiddlewareMount::Request);
        assert_eq!(context.operation(), Some(OperationKind::ProviderHttp));
        self.endpoints
            .lock()
            .unwrap()
            .push(context.endpoint().to_owned());
        if self.check_form {
            assert!(request.body().starts_with(b"--client\r\n"));
            assert!(request.body().ends_with(b"end\r\n--client--\r\n"));
        }
        next.run(request)
    }
}

fn upload(files: &[&[u8]], fields: &[(&str, &str)]) -> Request<Body> {
    let mut data = Vec::new();
    for &(name, value) in fields {
        data.extend_from_slice(
            format!(
                "--client\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    for file in files {
        data.extend_from_slice(b"--client\r\nContent-Disposition: form-data; name=\"file\"; filename=\"private.wav\"\r\nContent-Type: application/octet-stream\r\n\r\n");
        data.extend_from_slice(file);
        data.extend_from_slice(b"\r\n");
    }
    data.extend_from_slice(b"--client--\r\n");
    Request::post(PATH)
        .header("authorization", format!("Bearer {KEY}"))
        .header(CONTENT_TYPE, "multipart/form-data; boundary=client")
        .body(Body::from(data))
        .unwrap()
}

#[tokio::test]
async fn transcription_sends_only_audio_and_language_and_returns_only_text() {
    let text = " 听写\n第二行 🎤 ";
    let response = json!({"text":text,"asset_pointer":"private","conversation_detail_metadata":{"id":"foreign"}});
    let capture = Capture::with_json(response.to_string().into());
    let app = api_router(capture.clone()).await;
    let audio = vec![0xff; 2 * 1024 * 1024 + 1];
    for format in [None, Some("json"), Some("text")] {
        let mut fields = vec![
            ("language", "zh"),
            ("model", "whisper-1"),
            ("prompt", "secret"),
        ];
        if let Some(format) = format {
            fields.push(("response_format", format));
        }
        let result = app
            .clone()
            .oneshot(upload(&[&audio], &fields))
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        assert!(result.headers().contains_key("x-gateway-request-id"));
        let mime = result.headers()[CONTENT_TYPE].clone();
        let bytes = to_bytes(result.into_body(), 1024).await.unwrap();
        if format == Some("text") {
            assert_eq!(mime, "text/plain; charset=utf-8");
            assert_eq!(&bytes[..], text.as_bytes());
        } else {
            assert_eq!(mime, "application/json");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"text":text})
            );
        }
        let (Operation::ProviderHttp(http), meta) = capture.operation().unwrap() else {
            panic!("expected HTTP");
        };
        assert_eq!(meta.endpoint, PATH);
        assert!(!meta.stream);
        assert_eq!(http.endpoint(), "transcribe");
        assert!(http.headers().is_empty());
        let mut received = http.payload().body().to_vec();
        assert!(received.len() < audio.len());
        let upload = http.payload().upload().unwrap();
        let mut tail = upload.take().unwrap();
        assert!(upload.clone().take().is_none());
        while let Some(frame) = tail.next().await {
            match frame.unwrap() {
                HttpUploadFrame::Data(chunk) => received.extend_from_slice(&chunk),
                HttpUploadFrame::Fields(fields) => assert!(fields.is_empty()),
            }
        }
        assert_eq!(received, audio);
        let context = http.payload().context();
        assert_eq!(context["file_extension"], "wav");
        assert_eq!(context["file_type"], "application/octet-stream");
        assert_eq!(context["language"], "zh");
        let encoded = serde_json::to_string(context).unwrap();
        for secret in ["private", "secret", "whisper-1", "response_format"] {
            assert!(!encoded.contains(secret));
        }
    }
}

#[tokio::test]
async fn transcription_rejects_invalid_uploads_before_execution() {
    let capture = Capture::new();
    let app = api_router(capture.clone()).await;
    let result = app
        .clone()
        .oneshot(Request::post(PATH).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::UNAUTHORIZED);
    for request in [
        upload(&[], &[("language", "en")]),
        upload(&[b""], &[]),
        upload(&[b"a", b"b"], &[]),
        upload(&[b"a"], &[("language", "en"), ("language", "zh")]),
        upload(&[b"a"], &[("conversation_id", "foreign")]),
        upload(&[b"a"], &[("response_format", "srt")]),
        upload(&[b"a"], &[("stream", "true")]),
        Request::post(PATH)
            .header("authorization", format!("Bearer {KEY}"))
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    ] {
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        assert!(capture.operation().is_none());
    }
}

#[tokio::test]
async fn transcription_rejects_success_without_a_string_transcript() {
    let capture = Capture::with_json(Bytes::from_static(
        br#"{"text":null,"asset_pointer":"private"}"#,
    ));
    let result = api_router(capture)
        .await
        .oneshot(upload(&[b"audio"], &[]))
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::BAD_GATEWAY);
    let body = to_bytes(result.into_body(), 1024).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("private"));
}

#[tokio::test]
async fn transcription_allows_empty_plain_text_for_silence() {
    let capture = Capture::with_json(Bytes::from_static(br#"{"text":""}"#));
    let result = api_router(capture)
        .await
        .oneshot(upload(&[b"silence"], &[("response_format", "text")]))
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.headers()[CONTENT_TYPE], "text/plain; charset=utf-8");
    assert!(to_bytes(result.into_body(), 1024).await.unwrap().is_empty());
}

#[tokio::test]
async fn transcription_validates_fields_after_audio_during_execution() {
    let mut capture = Capture::with_json(Bytes::from_static(br#"{"text":"yes"}"#));
    Arc::get_mut(&mut capture).unwrap().inspect_upload = Some(|upload| {
        Box::pin(async move {
            let mut tail = upload.take().unwrap();
            let mut end = Vec::new();
            while let Some(frame) = tail.next().await {
                match frame.unwrap() {
                    HttpUploadFrame::Data(chunk) => end.extend_from_slice(&chunk),
                    HttpUploadFrame::Fields(fields) => {
                        assert_eq!(end, b"end");
                        assert_eq!(Value::Object(fields), json!({"language":"en"}));
                        return;
                    }
                }
            }
            panic!("missing fields");
        })
    });
    let mut request = upload(&[], &[]);
    let entered = Arc::downgrade(&capture);
    *request.body_mut() = Body::from_stream(async_stream::stream! {
        yield Ok::<_, std::io::Error>(Bytes::from_static(b"--client\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\nstart"));
        let (Operation::ProviderHttp(http), _) = entered.upgrade().unwrap().operation().expect("execution before next chunk") else { panic!("expected HTTP") };
        assert_eq!(http.payload().body().as_ref(), b"start");
        yield Ok(Bytes::from_static(b"end\r\n--client\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nen\r\n--client\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\ntext\r\n--client--\r\n"));
    });
    let response = api_router(capture).await.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(to_bytes(response.into_body(), 1024).await.unwrap(), "yes");
}

#[tokio::test]
async fn transcription_enforces_the_frozen_limit_with_or_without_content_length() {
    let mut capture = Capture::new();
    Arc::get_mut(&mut capture).unwrap().limit = Some(1024);
    let app = api_router(capture.clone()).await;
    let mut declared = upload(&[b"audio"], &[]);
    declared.headers_mut().insert("content-length", 1025.into());
    let mut chunked = upload(&[], &[]);
    *chunked.body_mut() = Body::from_stream(futures::stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(
            b"--client\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\n",
        )),
        Ok(Bytes::from(vec![b'a'; 1000])),
    ]));
    for request in [declared, chunked, upload(&[&[0; 1024]], &[])] {
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "request_too_large");
        assert!(capture.operation().is_none());
    }
}

#[tokio::test]
async fn transcription_matching_request_middleware_receives_the_entire_multipart() {
    let mut capture = Capture::with_json(Bytes::from_static(br#"{"text":"yes"}"#));
    let middleware = Arc::new(ScopedMiddleware {
        mount: MiddlewareMount::Request,
        endpoints: Mutex::new(Vec::new()),
        check_form: true,
    });
    Arc::get_mut(&mut capture).unwrap().middleware = Some(middleware.frozen());
    let mut audio = vec![0xff; 128 * 1024];
    audio.extend_from_slice(b"end");
    let response = api_router(capture.clone())
        .await
        .oneshot(upload(&[&audio], &[]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(*middleware.endpoints.lock().unwrap(), [PATH]);
    let (Operation::ProviderHttp(http), _) = capture.operation().unwrap() else {
        panic!("expected HTTP")
    };
    assert!(http.payload().upload().is_none());
    assert_eq!(http.payload().body().as_ref(), audio);
}

#[tokio::test]
async fn transcription_buffers_audio_only_for_relevant_middleware() {
    let audio = vec![0xff; 96 * 1024];
    for mount in [
        MiddlewareMount::Attempt,
        MiddlewareMount::Outbound,
        MiddlewareMount::WebSocket,
    ] {
        let mut capture = Capture::with_json(Bytes::from_static(br#"{"text":"yes"}"#));
        let middleware = Arc::new(ScopedMiddleware {
            mount,
            endpoints: Mutex::new(Vec::new()),
            check_form: false,
        });
        Arc::get_mut(&mut capture).unwrap().middleware = Some(middleware.frozen());
        let response = api_router(capture.clone())
            .await
            .oneshot(upload(&[&audio], &[]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let (Operation::ProviderHttp(http), _) = capture.operation().unwrap() else {
            panic!("expected HTTP")
        };
        if mount == MiddlewareMount::WebSocket {
            assert!(http.payload().upload().is_some());
        } else {
            assert!(http.payload().upload().is_none());
            assert_eq!(http.payload().body().as_ref(), audio);
        }
    }
}

#[tokio::test]
async fn transcription_counts_metadata_and_rejects_duplicate_files_across_chunks() {
    let capture = Capture::new();
    let app = api_router(capture.clone()).await;
    let response = app
        .clone()
        .oneshot(upload(&[b"audio"], &[("prompt", &"a".repeat(65536))]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(capture.operation().is_none());
    let mut unterminated = upload(&[], &[]);
    *unterminated.body_mut() = Body::from(vec![b'a'; 256 * 1024]);
    assert_eq!(
        app.clone().oneshot(unterminated).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let audio = vec![0xff; 96 * 1024];
    app.oneshot(upload(&[&audio, b"second"], &[]))
        .await
        .unwrap();
    let (Operation::ProviderHttp(http), _) = capture.operation().unwrap() else {
        panic!("expected HTTP")
    };
    let mut stream = http.payload().upload().unwrap().take().unwrap();
    while let Some(frame) = stream.next().await {
        match frame {
            Ok(HttpUploadFrame::Data(_)) => {}
            Err(HttpUploadError::Invalid("Duplicate transcription field.")) => return,
            _ => panic!("expected duplicate field rejection"),
        }
    }
    panic!("accepted a second file");
}
