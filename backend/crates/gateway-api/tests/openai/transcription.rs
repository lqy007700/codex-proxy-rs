//! 听写表单与响应原文、上传预算和中间件交付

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
use gateway_core::operation::{HttpUpload, HttpUploadError, Operation, OperationKind};
use gateway_core::routing::extensions::{ExtensionSetId, ExtensionSetLease, ExtensionSetReference};
use serde_json::Value;
use tower::ServiceExt;

use super::{api_router, authenticated_client, authenticated_client_for_provider_with_limit};

const PATH: &str = "/v1/audio/transcriptions";
const KEY: &str = "sk_transcription_test";
const FORM_TYPE: &str = r#"multipart/form-data; boundary="client""#;

#[derive(Clone, Default)]
struct Capture {
    captured: Arc<Mutex<Option<StartProviderExecution>>>,
    response_headers: Option<Vec<ProviderResponseHeader>>,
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
        let response_headers = self.response_headers.clone();
        Box::pin(async move {
            if let Some((inspect, upload)) = upload {
                inspect(upload).await;
            }
            if let Some(headers) = response_headers {
                return Ok(StartedExecution {
                    request_id: ModelRequestId::new("req_transcription_headers").unwrap(),
                    created_at: SystemTime::now(),
                    stream: false,
                    session: Box::new(RawSession {
                        headers,
                        body: Bytes::from_static(b"v=0\r\n"),
                        status: 201,
                        finalized: AtomicBool::new(false),
                    }),
                });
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

struct RawSession {
    headers: Vec<ProviderResponseHeader>,
    body: Bytes,
    status: u16,
    finalized: AtomicBool,
}

impl ExecutionSession for RawSession {
    fn next_event(&mut self) -> BoxFuture<'_, Result<Option<CoordinatedEvent>, EngineError>> {
        Box::pin(async { unreachable!("transcription is buffered") })
    }

    fn collect_uncommitted(&mut self) -> BoxFuture<'_, Result<Vec<ProviderEvent>, EngineError>> {
        let body = self.body.clone();
        Box::pin(async move {
            Ok(vec![ProviderEvent::wire(
                ProtocolWireEvent::raw_http_body("openai", body).unwrap(),
            )])
        })
    }

    fn response_headers(&self) -> &[ProviderResponseHeader] {
        &self.headers
    }

    fn response_status_code(&self) -> Option<u16> {
        Some(self.status)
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

fn form(audio: &[u8], fields: &[(&str, &str)]) -> Bytes {
    let mut data = Vec::new();
    for &(name, value) in fields {
        data.extend_from_slice(
            format!(
                "--client\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    data.extend_from_slice(b"--client\r\nContent-Disposition: form-data; name=\"file\"; filename=\"private.wav\"\r\nContent-Type: application/octet-stream\r\n\r\n");
    data.extend_from_slice(audio);
    data.extend_from_slice(b"\r\n--client--\r\n");
    Bytes::from(data)
}

fn upload(body: impl Into<Body>) -> Request<Body> {
    Request::post(PATH)
        .header("authorization", format!("Bearer {KEY}"))
        .header(CONTENT_TYPE, FORM_TYPE)
        .body(body.into())
        .unwrap()
}

#[tokio::test]
async fn transcription_forwards_multipart_and_response_verbatim() {
    let response = Bytes::from_static(br#"{ "asset_pointer":"opaque", "text":"yes\n", "conversation_detail_metadata":{"n":1.00}, "extra":[1,2] }"#);
    let capture = Capture::with_json(response.clone());
    let body = form(
        &vec![0xff; 2 * 1024 * 1024 + 1],
        &[
            ("language", "zh"),
            ("model", "whisper-1"),
            ("prompt", "请保留空格 "),
            ("response_format", "text"),
            ("stream", "true"),
            ("extension[]", "one"),
            ("extension[]", "two"),
        ],
    );
    let result = api_router(capture.clone())
        .await
        .oneshot(upload(body.clone()))
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert!(result.headers().contains_key("x-gateway-request-id"));
    assert_eq!(result.headers()[CONTENT_TYPE], "application/json");
    assert_eq!(to_bytes(result.into_body(), 1024).await.unwrap(), response);
    let (Operation::ProviderHttp(http), meta) = capture.operation().unwrap() else {
        panic!("expected HTTP");
    };
    assert_eq!(meta.endpoint, PATH);
    assert!(!meta.stream);
    assert_eq!(http.endpoint(), "transcribe");
    let [header] = http.headers() else {
        panic!("expected only content type")
    };
    assert_eq!(header.name(), "content-type");
    assert_eq!(header.value(), FORM_TYPE);
    assert_eq!(http.payload().body(), &body);
}

#[tokio::test]
async fn transcription_preserves_upstream_status_and_raw_body_with_safe_headers() {
    let mut capture = Capture::new();
    Arc::get_mut(&mut capture).unwrap().response_headers = Some(vec![
        ProviderResponseHeader::new(
            "content-type",
            Bytes::from_static(b"text/plain; charset=utf-8"),
        ),
        ProviderResponseHeader::new("set-cookie", Bytes::from_static(b"private=1")),
    ]);
    let response = api_router(capture)
        .await
        .oneshot(upload(form(b"audio", &[])))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response.headers()[CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert!(!response.headers().contains_key("set-cookie"));
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap(),
        "v=0\r\n"
    );
}

#[tokio::test]
async fn transcription_checks_authentication_and_multipart_boundary() {
    let capture = Capture::new();
    let app = api_router(capture.clone()).await;
    let result = app
        .clone()
        .oneshot(Request::post(PATH).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::UNAUTHORIZED);
    let mut duplicate = upload("body");
    duplicate
        .headers_mut()
        .append(CONTENT_TYPE, FORM_TYPE.parse().unwrap());
    for request in [
        duplicate,
        upload(Body::empty()),
        {
            let mut request = upload("{}");
            request
                .headers_mut()
                .insert(CONTENT_TYPE, "application/json".parse().unwrap());
            request
        },
        {
            let mut request = upload("body");
            request
                .headers_mut()
                .insert(CONTENT_TYPE, "multipart/form-data".parse().unwrap());
            request
        },
    ] {
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        assert!(capture.operation().is_none());
    }
}

#[tokio::test]
async fn transcription_forwards_late_fields_without_waiting_for_the_whole_upload() {
    const FIRST: &[u8] =
        b"--client\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\nstart";
    const LAST: &[u8] =
        b"end\r\n--client\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\nsrt\r\n--client--\r\n";
    let reply = Bytes::from_static(br#"{"asset_pointer":"opaque","extra":true}"#);
    let mut capture = Capture::with_json(reply.clone());
    Arc::get_mut(&mut capture).unwrap().inspect_upload = Some(|upload| {
        Box::pin(async move {
            let mut tail = upload.take().unwrap();
            assert!(upload.clone().take().is_none());
            assert_eq!(tail.next().await.unwrap().unwrap().as_ref(), LAST);
            assert!(tail.next().await.is_none());
        })
    });
    let entered = Arc::downgrade(&capture);
    let request = upload(Body::from_stream(async_stream::stream! {
        yield Ok::<_, std::io::Error>(Bytes::from_static(FIRST));
        let (Operation::ProviderHttp(http), _) = entered.upgrade().unwrap().operation().expect("execution before next chunk") else { panic!("expected HTTP") };
        assert_eq!(http.payload().body().as_ref(), FIRST);
        yield Ok(Bytes::from_static(LAST));
    }));
    let response = api_router(capture).await.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(to_bytes(response.into_body(), 1024).await.unwrap(), reply);
}

#[tokio::test]
async fn transcription_enforces_the_frozen_limit_with_or_without_content_length() {
    let mut capture = Capture::new();
    Arc::get_mut(&mut capture).unwrap().limit = Some(1024);
    let app = api_router(capture.clone()).await;
    let mut declared = upload(form(b"audio", &[]));
    declared.headers_mut().insert("content-length", 1025.into());
    for request in [declared, upload(form(&[0; 1024], &[]))] {
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "request_too_large");
        assert!(capture.operation().is_none());
    }
    let chunked = Body::from_stream(futures::stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(b"--client\r\n")),
        Ok(Bytes::from(vec![b'a'; 1014])),
        Ok(Bytes::from_static(b"x")),
    ]));
    app.oneshot(upload(chunked)).await.unwrap();
    let (Operation::ProviderHttp(http), _) = capture.operation().unwrap() else {
        panic!("expected HTTP");
    };
    let mut stream = http.payload().upload().unwrap().take().unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap().len(), 1014);
    assert!(matches!(
        stream.next().await,
        Some(Err(HttpUploadError::TooLarge))
    ));
    assert!(stream.next().await.is_none());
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
    let body = form(&audio, &[]);
    let response = api_router(capture.clone())
        .await
        .oneshot(upload(body.clone()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(*middleware.endpoints.lock().unwrap(), [PATH]);
    let (Operation::ProviderHttp(http), _) = capture.operation().unwrap() else {
        panic!("expected HTTP")
    };
    assert!(http.payload().upload().is_none());
    assert_eq!(http.payload().body(), &body);
}

#[tokio::test]
async fn transcription_buffers_the_form_only_for_relevant_middleware() {
    let body = form(&vec![0xff; 96 * 1024], &[]);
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
            .oneshot(upload(Body::from_stream(futures::stream::iter([
                Ok::<_, std::io::Error>(body.slice(..1024)),
                Ok(body.slice(1024..)),
            ]))))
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
            assert_eq!(http.payload().body(), &body);
        }
    }
}
