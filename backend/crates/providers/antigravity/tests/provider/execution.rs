//! 真实 Provider 的发送时机、画像、取消与错误诊断合同

use crate::{
    profile::{Selection, object},
    support::{Fixture, context, request},
};
use futures::{StreamExt, TryStreamExt};
use gateway_core::{
    account::{
        AccountSelectionPolicy, CredentialState, OpaqueProviderData, QuotaState, RotationStrategy,
    },
    engine::{
        AccountAttemptContext, AttemptContext, ModelRequestId, RequestAttemptContext,
        probe::AccountProbeTarget, provider::Provider,
    },
    error::ProviderErrorKind,
    lifecycle::CancellationToken,
    policy::ClientApiKeyId,
    routing::ProviderKind,
    upstream::UpstreamSendState,
};
use serde_json::json;
use std::{
    num::NonZeroU32,
    sync::atomic::Ordering,
    time::{Duration, SystemTime},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, header, method, path},
};

fn frozen_profile() -> OpaqueProviderData {
    Selection::parse(&object(json!({"client":"cli","platform":"linux","versionMode":"fixed","clientVersion":"1.5.14","arch":null}))).unwrap().resolve("9.9.9").frozen()
}

async fn released(fixture: &Fixture) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while fixture.store.active_leases() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("stream releases its account lease");
}

#[tokio::test]
async fn returning_and_dropping_unpolled_stream_never_sends_and_releases_lease() {
    let upstream = MockServer::start().await;
    let fixture = Fixture::new(&upstream.uri());
    let stream = fixture
        .provider
        .clone()
        .execute(
            request(false),
            context(frozen_profile(), CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(fixture.store.active_leases(), 1);
    assert!(upstream.received_requests().await.unwrap().is_empty());
    drop(stream);
    released(&fixture).await;
    assert!(upstream.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn polling_sends_the_frozen_profile_and_authorized_credential() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1internal:generateContent"))
        .and(header("authorization", "Bearer fixture-access"))
        .and(header("user-agent", "antigravity/cli/1.5.14 (aidev_client; os_type=linux; arch=amd64; auth_method=consumer)"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"response":{"responseId":"fixture-response","candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}})))
        .expect(1).mount(&upstream).await;
    let fixture = Fixture::new(&upstream.uri());
    let stream = fixture
        .provider
        .clone()
        .execute(
            request(false),
            context(frozen_profile(), CancellationToken::new()),
        )
        .await
        .unwrap();
    assert!(upstream.received_requests().await.unwrap().is_empty());
    let events = stream.try_collect::<Vec<_>>().await.unwrap();
    assert!(events.iter().any(|event| event.has_client_event()));
    released(&fixture).await;
}

#[tokio::test]
async fn scoped_prompt_rewrite_reaches_generation_and_count_requests() {
    use gateway_core::{
        engine::provider::ProviderRequest,
        operation::{
            GenerateRequest, Operation, ProtocolPayload, RawJsonPayload, TokenCountRequest,
        },
        settings::prompt_rewrite::{CompiledPromptRewrite, PromptRewriteRule},
    };

    let rule: PromptRewriteRule = serde_json::from_value(json!({
        "name":"fixture", "providers":["antigravity"], "matchMode":"prefix",
        "pattern":"client identity", "replacement":"rewritten identity"
    }))
    .unwrap();
    let compiled = CompiledPromptRewrite::new(vec![rule].into()).unwrap();
    let rules = compiled
        .for_provider(&ProviderKind::new("antigravity").unwrap())
        .unwrap();
    assert!(
        compiled
            .for_provider(&ProviderKind::new("other").unwrap())
            .is_none()
    );

    let contents = json!([
        {"role":"user","parts":[{"text":"previous question"}]},
        {"role":"model","parts":[{"text":"previous answer"}]},
        {"role":"user","parts":[{"text":"current question"}]}
    ]);
    for (protocol, count) in [("genai", false), ("genai", true), ("anthropic", true)] {
        let upstream = MockServer::start().await;
        let endpoint = if count {
            "/v1internal:countTokens"
        } else {
            "/v1internal:generateContent"
        };
        let response = if count {
            json!({"totalTokens":42})
        } else {
            json!({"response":{"responseId":"r","candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}})
        };
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .expect(1)
            .mount(&upstream)
            .await;
        let native = json!({"contents":contents,"systemInstruction":{"parts":[{"text":"client identity suffix"}]}});
        let body = if protocol == "anthropic" {
            json!({"model":"fixture-model","system":"client identity suffix","messages":[
                {"role":"user","content":"previous question"},
                {"role":"assistant","content":"previous answer"},
                {"role":"user","content":"current question"}
            ]})
        } else if count {
            json!({"generateContentRequest":native})
        } else {
            native
        };
        let operation = if count {
            Operation::CountTokens(TokenCountRequest::from_raw_json(
                RawJsonPayload::new(protocol, serde_json::to_vec(&body).unwrap().into()).unwrap(),
            ))
        } else {
            Operation::Generate(GenerateRequest::from_protocol_payload(
                ProtocolPayload::json_object(protocol, body.as_object().unwrap().clone()).unwrap(),
            ))
        };
        let fixture = Fixture::new(&upstream.uri());
        let mut profile = crate::profile::ClientProfile::from_frozen(&frozen_profile()).unwrap();
        profile.system_prompt = "profile identity".into();
        let request_context = RequestAttemptContext::new(
            ModelRequestId::new("req_rewrite").unwrap(),
            ClientApiKeyId::new("key_fixture").unwrap(),
        )
        .with_request_profile(Some(profile.frozen()))
        .with_prompt_rewrite_rules(Some(rules.clone()));
        let stream = fixture
            .provider
            .clone()
            .execute(
                ProviderRequest::new(operation, request(false).candidate().clone()),
                crate::support::context_with_request(request_context, CancellationToken::new()),
            )
            .await
            .unwrap();
        stream.try_collect::<Vec<_>>().await.unwrap();
        let sent = upstream.received_requests().await.unwrap();
        let body: serde_json::Value = sent[0].body_json().unwrap();
        assert_eq!(
            body["request"]["systemInstruction"]["parts"],
            json!([
                {"text":"profile identity"}, {"text":"rewritten identity suffix"}
            ]),
            "{protocol} count={count}"
        );
        assert_eq!(
            body["request"]["contents"], contents,
            "{protocol} count={count}"
        );
        released(&fixture).await;
    }
}

#[tokio::test]
async fn cancellation_before_poll_does_not_send_or_leak_the_lease() {
    let upstream = MockServer::start().await;
    let fixture = Fixture::new(&upstream.uri());
    let cancellation = CancellationToken::new();
    let mut stream = fixture
        .provider
        .clone()
        .execute(
            request(false),
            context(frozen_profile(), cancellation.clone()),
        )
        .await
        .unwrap();
    cancellation.cancel();
    let error = stream.next().await.unwrap().expect_err("cancelled stream");
    assert_eq!(error.kind(), ProviderErrorKind::Cancelled);
    assert_eq!(error.send_state(), UpstreamSendState::NotSent);
    drop(stream);
    released(&fixture).await;
    assert!(upstream.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn upstream_rejections_preserve_status_without_exposing_sensitive_diagnostics() {
    for (status, kind, body, has_details) in [
        (
            401,
            ProviderErrorKind::Unauthorized,
            "upstream-sensitive rejection",
            true,
        ),
        (
            429,
            ProviderErrorKind::RateLimited,
            "upstream-sensitive throttle",
            true,
        ),
        (
            429,
            ProviderErrorKind::RateLimited,
            "access_token=fixture-access",
            false,
        ),
    ] {
        let upstream = MockServer::start().await;
        Mock::given(path("/v1internal:generateContent"))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .expect(1)
            .mount(&upstream)
            .await;
        let fixture = Fixture::new(&upstream.uri());
        let stream = fixture
            .provider
            .clone()
            .execute(
                request(false),
                context(frozen_profile(), CancellationToken::new()),
            )
            .await
            .unwrap();
        let error = stream
            .try_collect::<Vec<_>>()
            .await
            .expect_err("upstream rejection");
        assert_eq!(error.kind(), kind);
        assert_eq!(fixture.store.expired.load(Ordering::SeqCst), status == 401);
        assert_eq!(error.upstream_status(), Some(status));
        assert_eq!(error.send_state(), UpstreamSendState::Sent);
        let ordinary = format!("{error:?} {error}");
        assert!(!ordinary.contains("upstream-sensitive"));
        assert!(!ordinary.contains("fixture-access"));
        let details = error.error_details().unwrap_or_default();
        assert_eq!(details.contains("upstream-sensitive"), has_details);
        assert!(!details.contains("fixture-access"));
        released(&fixture).await;
    }
}

fn diagnostic_context(target: AccountProbeTarget) -> AttemptContext {
    let request_context = RequestAttemptContext::new(
        ModelRequestId::new("req_probe").unwrap(),
        ClientApiKeyId::new("key_probe").unwrap(),
    );
    AttemptContext::new(
        request_context,
        NonZeroU32::MIN,
        SystemTime::now() + Duration::from_secs(5),
        AccountSelectionPolicy::new(RotationStrategy::Smart, NonZeroU32::MIN),
        AccountAttemptContext::diagnostic(Default::default(), target, None),
        None,
        CancellationToken::new(),
    )
}

async fn mock_project(upstream: &MockServer) {
    Mock::given(path("/v1internal:loadCodeAssist"))
        .and(header("authorization", "Bearer fixture-access"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"cloudaicompanionProject":"probe-project"})),
        )
        .expect(1)
        .mount(upstream)
        .await;
}

#[tokio::test]
async fn model_group_menu_routes_responses_and_native_generation_to_declared_members() {
    use gateway_core::{
        engine::provider::ProviderRequest,
        operation::{GenerateRequest, Operation, ProtocolPayload},
        routing::{ConfigRevision, ProviderModel, PublicModelId, RoutingContext, RuntimeSnapshot},
        settings::SettingsValues,
    };
    let upstream = MockServer::start().await;
    let fixture = Fixture::new(&upstream.uri());
    *fixture.store.primary().catalog.lock().unwrap() = None;
    mock_project(&upstream).await;
    Mock::given(path("/v1internal:fetchAvailableModels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": {
                "gemini-4-hydrogen-medium": {"displayName":"Hydrogen Medium","maxTokens":1048576,"maxOutputTokens":65536,"supportsImages":true,"tagDescription":"Leaving on Nov 30."},
                "gemini-4-hydrogen-high": {"displayName":"Hydrogen High","maxTokens":900000,"maxOutputTokens":262144,"supportsImages":true,"tagDescription":"Leaving on Nov 30."},
                "gemini-4-hydrogen-sonar": {"displayName":"Hydrogen Sonar"}
            },
            "webSearchModelIds": ["search-only"],
            "groupedModels": {
                "gemini-4-hydrogen": {"displayName":"Gemini 4 Hydrogen","supportedThinkingLevels":[
                    {"thinkingSuffix":"MEDIUM"}, {"thinkingSuffix":"high"},
                    {"thinkingSuffix":"low"}, {"thinkingSuffix":"../sonar"}
                ]},
                "unknown-family": {"supportedThinkingLevels":[{"thinkingSuffix":"medium"}]}
            }
        })))
        .expect(1)
        .mount(&upstream)
        .await;
    fixture
        .catalog
        .reconcile(&CancellationToken::new())
        .await
        .unwrap();
    let kind = ProviderKind::new("antigravity").unwrap();
    let models = fixture.provider.query_model_capabilities().await.unwrap();
    assert_eq!(models.len(), 4);
    let group = models
        .iter()
        .find(|model| model.upstream_model().as_str() == "gemini-4-hydrogen")
        .unwrap();
    let menu = group.presentation().unwrap();
    assert_eq!(menu.display_name(), Some("Gemini 4 Hydrogen"));
    assert_eq!(menu.supported_reasoning_efforts(), ["medium", "high"]);
    assert_eq!(menu.default_reasoning_effort(), Some("medium"));
    assert_eq!(
        models
            .iter()
            .filter(|entry| entry.presentation().is_some())
            .count(),
        1
    );
    let snapshot = RuntimeSnapshot::new(
        ConfigRevision::new(1).unwrap(),
        SettingsValues::new(2, "smart", Default::default(), None, None),
        vec![kind.clone()],
        models
            .iter()
            .map(|model| {
                let entry = ProviderModel::new(
                    kind.clone(),
                    model.upstream_model().clone(),
                    model.capabilities().clone(),
                );
                match model.presentation() {
                    Some(presentation) => entry.with_presentation(presentation.clone()),
                    None => entry,
                }
            })
            .collect(),
        vec![],
    )
    .unwrap();
    let profiles = snapshot.public_model_profiles_for_scope(&fixture.store.account_scope());
    let menu = profiles[0].presentation();
    assert!(menu.image_input());
    assert_eq!(menu.context_window_tokens(), Some(900000));
    assert_eq!(
        menu.max_context_window_tokens(),
        menu.context_window_tokens()
    );
    assert_eq!(menu.description(), Some("Leaving on Nov 30."));
    for stream in [false, true] {
        let response = json!({"response":{"candidates":[{"content":{"parts":[{"text":"OK"}]},"finishReason":"STOP"}]}});
        let path_name = if stream {
            "/v1internal:streamGenerateContent"
        } else {
            "/v1internal:generateContent"
        };
        let template = if stream {
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {response}\n\n"), "text/event-stream")
        } else {
            ResponseTemplate::new(200).set_body_json(response)
        };
        Mock::given(path(path_name))
            .and(body_partial_json(json!({"model":"gemini-4-hydrogen-medium", "project":"probe-project", "request":{"generationConfig":{"maxOutputTokens":65536,"thinkingConfig":{"thinkingLevel":"MEDIUM","includeThoughts":true}}}})))
            .respond_with(template).expect(1).mount(&upstream).await;
        let body = json!({"contents":[{"role":"user","parts":[{"text":"Reply only OK."}]}],"generationConfig":{"maxOutputTokens":65536,"thinkingConfig":{"thinkingLevel":"MEDIUM","includeThoughts":true}}});
        let operation = Operation::Generate(
            GenerateRequest::from_protocol_payload(
                ProtocolPayload::json_object("genai", body.as_object().unwrap().clone())
                    .unwrap()
                    .with_context(json!({"stream":stream}).as_object().unwrap().clone()),
            )
            .requiring_native_protocol(),
        );
        let plan = snapshot
            .plan(
                &PublicModelId::new("gemini-4-hydrogen").unwrap(),
                &operation,
                fixture.store.account_scope(),
                &RoutingContext::default(),
            )
            .unwrap();
        let request = ProviderRequest::new(operation, plan.candidates()[0].clone());
        let events = fixture
            .provider
            .clone()
            .execute(request, context(frozen_profile(), CancellationToken::new()))
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(events.iter().any(|event| event.has_client_event()));
        released(&fixture).await;
    }
    Mock::given(path("/v1internal:streamGenerateContent"))
        .and(body_partial_json(json!({"model":"gemini-4-hydrogen-high","request":{"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"image/png","data":"AA=="}}]}]}})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"OK\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
            "text/event-stream",
        )).expect(1).mount(&upstream).await;
    let body = json!({"model":group.upstream_model().as_str(),"input":[{"role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,AA=="}]}],"reasoning":{"effort":"high"}});
    let operation = Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", body.as_object().unwrap().clone()).unwrap(),
    ));
    let plan = snapshot
        .plan(
            &PublicModelId::new(group.upstream_model().as_str()).unwrap(),
            &operation,
            fixture.store.account_scope(),
            &RoutingContext::default(),
        )
        .unwrap();
    let events = fixture
        .provider
        .clone()
        .execute(
            ProviderRequest::new(operation, plan.candidates()[0].clone()),
            context(frozen_profile(), CancellationToken::new()),
        )
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert!(
        events
            .iter()
            .flat_map(|event| event.canonical_facts())
            .any(|fact| matches!(fact, gateway_core::event::GatewayEvent::Completed(_)))
    );
    released(&fixture).await;

    let body = json!({
        "contents":[{"role":"user","parts":[{"text":"Find the source"}]}],
        "tools":[{"googleSearch":{"enhancedContent":{"imageSearch":{"maxResultCount":5}}}}],
        "generationConfig":{"candidateCount":1}
    });
    let native = |body: &serde_json::Value, stream| {
        Operation::Generate(
            GenerateRequest::from_protocol_payload(
                ProtocolPayload::json_object("genai", body.as_object().unwrap().clone())
                    .unwrap()
                    .with_context(json!({"stream":stream}).as_object().unwrap().clone()),
            )
            .requiring_native_protocol(),
        )
    };
    let route = |name, operation: &Operation| {
        snapshot.plan(
            &PublicModelId::new(name).unwrap(),
            operation,
            fixture.store.account_scope(),
            &RoutingContext::default(),
        )
    };
    let grounded = json!({"candidates":[{"content":{"parts":[{"text":"Found"}]},"finishReason":"STOP",
        "groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://example.org/source"}}]}}]});
    let group_name = group.upstream_model().as_str();
    let explicit = "gemini-4-hydrogen-medium";
    for (requested, target, search) in [
        ("gemini-3.1-flash-lite-preview", "search-only", true),
        (group_name, "search-only", true),
        (explicit, explicit, false),
    ] {
        let operation = native(&body, false);
        let plan = route(requested, &operation).unwrap();
        let [candidate] = plan.candidates() else {
            panic!("one eligible model expected")
        };
        assert_eq!(candidate.uses_dedicated_web_search(), search);
        assert_eq!(candidate.upstream_model().unwrap().as_str(), target);
        let _mock = Mock::given(path("/v1internal:generateContent"))
            .and(body_partial_json(json!({"model":target,"request":body})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"response":grounded})))
            .expect(1)
            .mount_as_scoped(&upstream)
            .await;
        let events = fixture
            .provider
            .clone()
            .execute(
                ProviderRequest::new(operation, candidate.clone()),
                context(frozen_profile(), CancellationToken::new()),
            )
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let wire = events
            .iter()
            .find_map(|event| event.wire_event()?.raw_json_body())
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(wire).unwrap(),
            grounded
        );
        let requests = upstream.received_requests().await.unwrap();
        let sent: serde_json::Value = requests.last().unwrap().body_json().unwrap();
        assert_eq!(
            sent.get("requestType").and_then(serde_json::Value::as_str),
            search.then_some("web_search")
        );
        released(&fixture).await;
    }
    let mut mixed = body.clone();
    mixed["tools"]
        .as_array_mut()
        .unwrap()
        .push(json!({"functionDeclarations":[{"name":"lookup"}]}));
    let mut reasoning = body.clone();
    reasoning["generationConfig"]["thinkingConfig"] = json!({"thinkingLevel":"UNSUPPORTED"});
    for operation in [
        native(&body, true),
        native(&mixed, false),
        native(&reasoning, false),
    ] {
        assert!(matches!(
            route(group_name, &operation),
            Err(gateway_core::validation::RoutingError::InvalidReasoningVariant)
        ));
        assert!(matches!(
            route("gemini-3.1-flash-lite-preview", &operation),
            Err(gateway_core::validation::RoutingError::ModelNotFound { .. })
        ));
    }
    let operation = native(&body, false);
    let helper = PublicModelId::new("gemini-3.1-flash-lite-preview").unwrap();
    for target in [explicit, "missing-mapped-model"] {
        let settings = snapshot
            .settings()
            .clone()
            .with_model_mappings([(helper.as_str().to_owned(), target.to_owned())].into());
        let result = snapshot.with_settings(&settings).unwrap().plan(
            &helper,
            &operation,
            fixture.store.account_scope(),
            &RoutingContext::default(),
        );
        if target == explicit {
            let plan = result.unwrap();
            assert_eq!(
                plan.candidates()[0].upstream_model().unwrap().as_str(),
                target
            );
            assert!(!plan.candidates()[0].uses_dedicated_web_search());
        } else {
            assert!(matches!(
                result,
                Err(gateway_core::validation::RoutingError::ModelNotFound { .. })
            ));
        }
    }
    let plan = route(group_name, &operation).unwrap();
    assert_search_middleware_cannot_remove_tool(
        &fixture,
        &upstream,
        ProviderRequest::new(operation, plan.candidates()[0].clone()),
    )
    .await;
    upstream.verify().await;
}

async fn assert_search_middleware_cannot_remove_tool(
    fixture: &Fixture,
    upstream: &MockServer,
    request: gateway_core::engine::provider::ProviderRequest,
) {
    use gateway_core::{
        engine::{
            execution::ClientTransport,
            middleware::{
                FrozenMiddlewarePlan, MiddlewareContext, MiddlewareError, MiddlewareNext,
                MiddlewarePlan, MiddlewareRequest, MiddlewareResponse,
            },
        },
        routing::extensions::{ExtensionSetId, ExtensionSetLease, ExtensionSetReference},
    };
    use std::sync::Arc;

    #[derive(Debug)]
    struct RemoveSearchTool;

    impl ExtensionSetLease for RemoveSearchTool {
        fn is_ready(&self) -> bool {
            true
        }
    }

    impl MiddlewarePlan for RemoveSearchTool {
        fn handle(
            &self,
            _: MiddlewareContext,
            request: MiddlewareRequest,
            next: MiddlewareNext,
        ) -> futures::future::BoxFuture<'static, Result<MiddlewareResponse, MiddlewareError>>
        {
            let mut body: serde_json::Map<String, serde_json::Value> =
                serde_json::from_slice(request.body()).unwrap();
            assert!(body.remove("tools").is_some());
            let protocol = request.protocol().to_owned();
            let headers = request.headers().to_vec();
            let body = serde_json::to_vec(&body).unwrap().into();
            next.run(
                request
                    .replace_parts(protocol, headers, body, None)
                    .unwrap(),
            )
        }
    }

    let middleware = Arc::new(RemoveSearchTool);
    let plan = FrozenMiddlewarePlan::new(
        middleware.clone(),
        ExtensionSetReference::new(ExtensionSetId::new("fixture".into()).unwrap(), middleware),
    );
    let context = RequestAttemptContext::new(
        ModelRequestId::new("req_fixture").unwrap(),
        ClientApiKeyId::new("key_fixture").unwrap(),
    )
    .with_request_profile(Some(frozen_profile()))
    .with_middleware(
        Some(plan),
        Arc::from([]),
        "/v1beta/models/gemini-4-hydrogen:generateContent".into(),
        ClientTransport::HttpSse,
    );
    let sent = upstream.received_requests().await.unwrap().len();
    let Err(error) = fixture
        .provider
        .clone()
        .execute(
            request,
            crate::support::context_with_request(context, CancellationToken::new()),
        )
        .await
    else {
        panic!("removing the search tool must fail before sending")
    };
    assert_eq!(error.kind(), ProviderErrorKind::InvalidRequest);
    assert_eq!(error.send_state(), UpstreamSendState::NotSent);
    assert_eq!(upstream.received_requests().await.unwrap().len(), sent);
    released(fixture).await;
}

#[tokio::test]
async fn disabled_account_probe_discovers_its_own_project_on_first_poll() {
    let upstream = MockServer::start().await;
    mock_project(&upstream).await;
    Mock::given(path("/v1internal:generateContent"))
        .and(header("authorization", "Bearer fixture-access"))
        .and(body_partial_json(json!({"model":"fixture-model","project":"probe-project"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"response":{"candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}})))
        .expect(1).mount(&upstream).await;
    let fixture = Fixture::new(&upstream.uri());
    let selected = {
        let mut loaded = fixture.store.primary().loaded.lock().unwrap();
        loaded.account = loaded.account.clone().with_account_facts(
            false,
            CredentialState::Ready,
            QuotaState::unknown(),
            None,
            None,
        );
        loaded.account.id().clone()
    };
    fixture.store.primary().catalog.lock().unwrap().take();
    assert!(
        fixture
            .provider
            .query_model_capabilities()
            .await
            .unwrap()
            .is_empty()
    );
    let ordinary = fixture
        .provider
        .clone()
        .execute(
            request(false),
            context(frozen_profile(), CancellationToken::new()),
        )
        .await;
    assert!(matches!(ordinary, Err(error) if error.kind() == ProviderErrorKind::NoEligibleAccount));

    let stream = fixture
        .provider
        .clone()
        .execute(
            request(false),
            diagnostic_context(AccountProbeTarget::ConnectionTest(selected.clone())),
        )
        .await
        .unwrap();
    assert_eq!(stream.metadata().provider_account_id(), &selected);
    assert_eq!(fixture.store.active_leases(), 1);
    assert!(upstream.received_requests().await.unwrap().is_empty());
    let events = stream.try_collect::<Vec<_>>().await.unwrap();
    assert!(events.iter().any(|event| event.has_client_event()));
    released(&fixture).await;
}

#[tokio::test]
async fn connection_probe_reports_google_rejection_without_verification_links() {
    let details = json!([{
        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
        "reason": "VALIDATION_REQUIRED",
        "metadata": {"validation_error_message": "Complete SMS verification.", "validation_url": "https://accounts.example.test/verify?nonce=private"}
    }]);
    for (status, body, reason, message) in [
        (401, json!({}), None, None),
        (
            403,
            json!({"error":{"status":"PERMISSION_DENIED","message":"Access denied."}}),
            None,
            Some("Access denied."),
        ),
        (
            403,
            json!({"error":{"status":"PERMISSION_DENIED","message":"Verify your account to continue.","details":details}}),
            Some("VALIDATION_REQUIRED"),
            Some("Complete SMS verification."),
        ),
        (
            403,
            json!({"error":{"message":"fixture-access","details":details}}),
            None,
            None,
        ),
    ] {
        let upstream = MockServer::start().await;
        Mock::given(path("/v1internal:loadCodeAssist"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .mount(&upstream)
            .await;
        let fixture = Fixture::new(&upstream.uri());
        let account = fixture
            .store
            .primary()
            .loaded
            .lock()
            .unwrap()
            .account
            .id()
            .clone();
        let error = fixture
            .provider
            .clone()
            .execute(
                request(false),
                diagnostic_context(AccountProbeTarget::ConnectionTest(account)),
            )
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .expect_err("Google rejected the project lookup");
        assert_eq!(error.upstream_status(), Some(status));
        let visible = error.client_visible_upstream_error();
        assert_eq!(visible.and_then(|e| e.code()), reason);
        assert_eq!(visible.map(|e| e.message()), message);
        assert_eq!(
            visible.and_then(|e| e.error_type()),
            message.map(|_| "PERMISSION_DENIED")
        );
        assert!(error.client_visible_upstream_response().is_none());
        released(&fixture).await;
    }
}

#[tokio::test]
async fn recovery_probe_does_not_mutate_credentials_cooldowns_or_scheduling_feedback() {
    for (status, kind) in [
        (401, ProviderErrorKind::Unauthorized),
        (429, ProviderErrorKind::RateLimited),
    ] {
        let upstream = MockServer::start().await;
        mock_project(&upstream).await;
        Mock::given(path("/v1internal:generateContent"))
            .and(body_partial_json(json!({"project":"probe-project"})))
            .respond_with(ResponseTemplate::new(status).insert_header("retry-after", "30"))
            .expect(1)
            .mount(&upstream)
            .await;
        let fixture = Fixture::new(&upstream.uri());
        let account = fixture
            .store
            .primary()
            .loaded
            .lock()
            .unwrap()
            .account
            .id()
            .clone();
        let probe = diagnostic_context(AccountProbeTarget::FreezeRecovery(account.clone()));
        let stream = fixture
            .provider
            .clone()
            .execute(request(false), probe)
            .await
            .unwrap();
        let error = stream.try_collect::<Vec<_>>().await.unwrap_err();
        assert_eq!(error.kind(), kind);
        assert_eq!(error.upstream_status(), Some(status));
        assert!(!fixture.store.expired.load(Ordering::SeqCst));
        assert!(fixture.store.cooldowns.lock().unwrap().is_empty());
        assert_eq!(
            fixture
                .feedback
                .scheduling_signals(&ProviderKind::new("antigravity").unwrap(), &account),
            (None, None)
        );
        released(&fixture).await;
    }
}

#[tokio::test]
async fn native_json_and_sse_meter_final_usage_with_requested_model_prices() {
    use gateway_core::{
        engine::{ModelRequestId, RequestAttemptContext},
        event::{EventSequenceValidator, GatewayEvent},
        policy::ClientApiKeyId,
    };
    use std::{collections::BTreeMap, sync::Arc};

    for streaming in [false, true] {
        let upstream = MockServer::start().await;
        let response = json!({
            "modelVersion": "different-returned-version",
            "candidates": [{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}],
            "usageMetadata": {
                "promptTokenCount":100,"toolUsePromptTokenCount":10,
                "cachedContentTokenCount":20,"candidatesTokenCount":10,
                "thoughtsTokenCount":30,"totalTokenCount":150
            }
        });
        let (route, body, content_type) = if streaming {
            (
                "/v1internal:streamGenerateContent",
                format!(
                    "data: {}\n\ndata: {}\n\n",
                    json!({"response":{"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":6,"thoughtsTokenCount":10}}}),
                    json!({"response":response})
                ),
                "text/event-stream",
            )
        } else {
            (
                "/v1internal:generateContent",
                json!({"response":response}).to_string(),
                "application/json",
            )
        };
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, content_type))
            .expect(1)
            .mount(&upstream)
            .await;
        let fixture = Fixture::new(&upstream.uri());
        let attempt = RequestAttemptContext::new(
            ModelRequestId::new("req_fixture").unwrap(),
            ClientApiKeyId::new("key_fixture").unwrap(),
        )
        .with_request_profile(Some(frozen_profile()))
        .with_pricing(Arc::new(BTreeMap::from([(
            "antigravity".into(),
            BTreeMap::from([("fixture-model".into(), crate::billing_tests::pricing())]),
        )])));
        let events = fixture
            .provider
            .clone()
            .execute(
                request(streaming),
                crate::support::context_with_request(attempt, CancellationToken::new()),
            )
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        let mut validator = EventSequenceValidator::default();
        let mut costs = Vec::new();
        let mut observed = None;
        for fact in events.iter().flat_map(|event| event.canonical_facts()) {
            validator.observe(fact).unwrap();
            match fact {
                GatewayEvent::CalculatedCost(cost) => costs.push(cost),
                GatewayEvent::Usage(usage) => observed = Some(usage),
                _ => {}
            }
        }
        assert_eq!(costs.len(), 1);
        assert_eq!(costs[0].total().amount().canonical(), "0.000765");
        let recalculated = crate::billing::calculate(
            "unknown-model",
            observed.unwrap(),
            Some(&crate::billing_tests::pricing()),
        )
        .unwrap();
        assert_eq!(costs[0].total(), recalculated.total_amount());
        assert_eq!(observed.unwrap().reasoning_output_tokens, Some(30));
        assert_eq!(observed.unwrap().output_tokens, Some(40));
        released(&fixture).await;
    }
}

#[tokio::test]
async fn rate_limit_feedback_uses_model_scope_and_the_full_upstream_retry_delay() {
    let upstream = MockServer::start().await;
    Mock::given(path("/v1internal:generateContent")).respond_with(ResponseTemplate::new(429)
        .insert_header("retry-after", "2")
        .set_body_json(json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"90000.125s"}]}})))
        .expect(1).mount(&upstream).await;
    let fixture = Fixture::new(&upstream.uri());
    let started = std::time::SystemTime::now();
    let stream = fixture
        .provider
        .clone()
        .execute(
            request(false),
            context(frozen_profile(), CancellationToken::new()),
        )
        .await
        .unwrap();
    let error = stream.try_collect::<Vec<_>>().await.unwrap_err();
    assert_eq!(error.retry_after(), Some(Duration::from_millis(90_000_125)));
    {
        let values = fixture.store.cooldowns.lock().unwrap();
        assert_eq!(values.len(), 1);
        assert_eq!(
            values[0].scope(),
            &gateway_core::provider_ports::ProviderCooldownScope::upstream_model(
                gateway_core::routing::UpstreamModelId::new("fixture-model").unwrap()
            )
        );
        assert!(values[0].until() >= started + Duration::from_secs(90_000));
    }
    released(&fixture).await;
    assert!(!fixture.store.expired.load(Ordering::SeqCst));
    let blocked = fixture
        .provider
        .clone()
        .execute(
            request(false),
            context(frozen_profile(), CancellationToken::new()),
        )
        .await;
    assert!(matches!(blocked, Err(e) if e.kind() == ProviderErrorKind::NoEligibleAccount));
}

#[tokio::test]
async fn prewarm_and_continuation_never_send_inference() {
    use gateway_core::{
        engine::provider::ProviderRequest,
        error::{ContinuationRecoveryDisposition, GatewayError},
        operation::{GenerateRequest, Operation, ProtocolPayload},
    };
    let upstream = MockServer::start().await;
    let fixture = Fixture::new(&upstream.uri());
    let make = |body: serde_json::Value| {
        ProviderRequest::new(
            Operation::Generate(GenerateRequest::from_protocol_payload(
                ProtocolPayload::json_object("openai", body.as_object().unwrap().clone()).unwrap(),
            )),
            request(false).candidate().clone(),
        )
    };
    let warm = make(json!({"model":"client-model","generate":false,"input":[]}));
    let id = ModelRequestId::new("req_warm").unwrap();
    let frames = fixture
        .provider
        .local_websocket_prewarm(warm.operation(), &id)
        .unwrap();
    assert_eq!(frames.response_id, "resp_prewarm_req_warm");
    assert_eq!(frames.created.data()["response"]["model"], "client-model");
    assert_eq!(frames.created.data()["response"]["status"], "in_progress");
    assert_eq!(
        frames.completed.data()["response"]["id"],
        frames.response_id
    );
    assert_eq!(
        frames.completed.data()["response"]["usage"]["total_tokens"],
        0
    );
    for (body, code, recovery) in [
        (
            json!({"model":"client-model","generate":false,"input":[]}),
            Some("unsupported_prewarm"),
            None,
        ),
        (
            json!({"model":"client-model","generate":false,"previous_response_id":"resp_old","input":[]}),
            Some("previous_response_not_found"),
            Some(ContinuationRecoveryDisposition::ClientReplayRequired),
        ),
        (
            json!({"model":"client-model","previous_response_id":42,"input":[]}),
            None,
            None,
        ),
    ] {
        let req = make(body);
        let error = fixture
            .provider
            .clone()
            .execute(req, context(frozen_profile(), CancellationToken::new()))
            .await
            .err()
            .unwrap();
        assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        assert_eq!(
            GatewayError::from_provider(&error).client_error_code(),
            code
        );
        assert_eq!(error.continuation_recovery_disposition(), recovery);
    }
    assert!(upstream.received_requests().await.unwrap().is_empty());
    assert_eq!(fixture.store.scheduling_reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn translated_generation_delivers_terminal_wire_after_tail_usage() {
    use gateway_core::{
        engine::{execution::ClientTransport, provider::ProviderRequest},
        event::GatewayEvent,
        operation::{GenerateRequest, Operation, ProtocolPayload},
    };
    let chat = gateway_protocol::openai::chat::decode_chat_request(br#"{
        "model":"fixture-model","stream":true,"max_completion_tokens":100,"reasoning_effort":"none",
        "response_format":{"type":"json_schema","json_schema":{"name":"result","schema":{"type":"object"}}},
        "messages":[{"role":"system","content":"Project rules"},{"role":"developer","content":"Tool instructions"},{"role":"user","content":"hello"}]
    }"#).unwrap();
    let upstream = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1internal:streamGenerateContent"))
        .and(header("user-agent", "antigravity/cli/1.5.14 (aidev_client; os_type=linux; arch=amd64; auth_method=consumer)"))
        .and(body_partial_json(json!({"request":{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(concat!(
            "data: {\"response\":{\"responseId\":\"r\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
            "data: {\"response\":{\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":2}}}\n\n"
        ),"text/event-stream")).expect(3).mount(&upstream).await;
    for (protocol, transport, body) in [
        (
            "openai",
            ClientTransport::WebSocket,
            json!({"model":"fixture-model","instructions":"Project rules","input":[{"type":"message","role":"developer","content":"Tool instructions"},{"type":"message","role":"user","content":"hello"}],"max_output_tokens":100,"reasoning":{"effort":"none"},"text":{"format":{"type":"json_schema","schema":{"type":"object"}}}}),
        ),
        ("openai", ClientTransport::HttpSse, chat.responses.into()),
        (
            "anthropic",
            ClientTransport::HttpSse,
            json!({"model":"fixture-model","system":[{"type":"text","text":"Project rules"},{"type":"text","text":"Tool instructions"}],"messages":[{"role":"user","content":"hello"}],"max_tokens":100}),
        ),
    ] {
        let fixture = Fixture::new(&upstream.uri());
        let operation = Operation::Generate(GenerateRequest::from_protocol_payload(
            ProtocolPayload::json_object(protocol, body.as_object().unwrap().clone()).unwrap(),
        ));
        let request = ProviderRequest::new(operation, request(false).candidate().clone());
        let mut profile = crate::profile::ClientProfile::from_frozen(&frozen_profile()).unwrap();
        profile.system_prompt = "Frozen AGY prompt".into();
        let request_context = RequestAttemptContext::new(
            ModelRequestId::new("req_translation").unwrap(),
            ClientApiKeyId::new("key_fixture").unwrap(),
        )
        .with_request_profile(Some(profile.frozen()))
        .with_middleware(None, Default::default(), protocol.to_owned(), transport);
        let mut stream = fixture
            .provider
            .clone()
            .execute(
                request,
                crate::support::context_with_request(request_context, CancellationToken::new()),
            )
            .await
            .unwrap();
        let mut output = Vec::new();
        while let Some(event) = stream.next().await {
            let event = event.unwrap();
            let terminal = event
                .canonical_facts()
                .iter()
                .any(|f| matches!(f, GatewayEvent::Completed(_)));
            output.extend(stream.translate_native_response(event, terminal).unwrap());
        }
        let last = output.last().unwrap();
        assert_eq!(
            last.prefers_websocket_reconnect(),
            transport == ClientTransport::WebSocket
        );
        assert!(
            output[..output.len() - 1]
                .iter()
                .all(|event| !event.prefers_websocket_reconnect())
        );
        assert!(
            last.canonical_facts()
                .iter()
                .any(|f| matches!(f, GatewayEvent::Completed(_)))
        );
        let sent = upstream.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&sent.last().unwrap().body).unwrap();
        assert_eq!(body["request"]["generationConfig"]["maxOutputTokens"], 100);
        assert_eq!(
            body["request"]["systemInstruction"]["parts"],
            json!([
                {"text":"Frozen AGY prompt"},
                {"text":"Project rules"},
                {"text":"Tool instructions"},
            ])
        );
        assert!(
            output
                .iter()
                .filter_map(|event| event.response_observation())
                .any(|observation| observation.timings().first_token_ms.is_some())
        );
        if protocol == "openai" {
            assert_eq!(
                body["request"]["generationConfig"]["thinkingConfig"]["thinkingBudget"],
                0
            );
            assert_eq!(
                body["request"]["generationConfig"]["responseSchema"],
                json!({"type":"object"})
            );
        } else {
            assert_eq!(
                output[0].wire_event().unwrap().data()["message"]["model"],
                "fixture-model"
            );
        }
        let wire = last.wire_event().unwrap();
        assert_eq!(wire.protocol(), protocol);
        if protocol == "openai" {
            assert_eq!(wire.data()["type"], "response.completed");
            assert_eq!(wire.data()["response"]["usage"]["input_tokens"], 7);
        } else {
            assert_eq!(wire.data()["type"], "message_stop");
            assert!(
                output
                    .iter()
                    .filter_map(|e| e.wire_event())
                    .any(|w| w.data()["usage"]["input_tokens"] == 7)
            );
        }
        drop(stream);
        released(&fixture).await;
    }
}

#[tokio::test]
async fn required_search_uses_catalog_target_and_delivers_grounded_terminal() {
    use gateway_core::{
        engine::provider::ProviderRequest,
        event::GatewayEvent,
        operation::{GenerateRequest, Operation, ProtocolPayload},
        routing::{ConfigRevision, ProviderModel, PublicModelId, RoutingContext, RuntimeSnapshot},
        settings::SettingsValues,
    };
    let server = MockServer::start().await;
    let fixture = Fixture::new(&server.uri());
    {
        let mut catalog = fixture.store.primary().catalog.lock().unwrap();
        let (_, bytes) = catalog.as_mut().unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        value["webSearchModelIds"] = json!(["search-only", "not-selected"]);
        *bytes = value.to_string().into();
    }
    let kind = ProviderKind::new("antigravity").unwrap();
    let models = fixture.provider.query_model_capabilities().await.unwrap();
    assert!(
        !models
            .iter()
            .any(|m| m.upstream_model().as_str() == "search-only")
    );
    let snapshot = RuntimeSnapshot::new(
        ConfigRevision::new(1).unwrap(),
        SettingsValues::new(1, "smart", Default::default(), None, None),
        vec![kind.clone()],
        models
            .iter()
            .map(|m| {
                ProviderModel::new(
                    kind.clone(),
                    m.upstream_model().clone(),
                    m.capabilities().clone(),
                )
            })
            .collect(),
        vec![],
    )
    .unwrap();
    let search = json!({"type":"web_search","filters":{"allowed_domains":["example.org"]}});
    let choice = json!({"type":"allowed_tools","mode":"required","tools":[{"type":"web_search"}]});
    let body = json!({"model":"fixture-model","input":"你好","instructions":"Project rules","tool_choice":choice,"tools":[search,{"type":"function","name":"pwd"}],"include":["web_search_call.action.sources"]});
    let op = Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", body.as_object().unwrap().clone()).unwrap(),
    ));
    let plan = snapshot
        .plan(
            &PublicModelId::new("fixture-model").unwrap(),
            &op,
            fixture.store.account_scope(),
            &RoutingContext::default(),
        )
        .unwrap();
    let candidate = &plan.candidates()[0];
    assert_eq!(candidate.upstream_model().unwrap().as_str(), "search-only");
    assert!(candidate.uses_dedicated_web_search());
    Mock::given(path("/v1internal:generateContent")).and(body_partial_json(json!({
        "model":"search-only","requestType":"web_search","request":{"tools":[{"googleSearch":{"includedDomains":["example.org"]}}],"contents":[{"role":"user","parts":[{"text":"你好"}]}]}
    }))).respond_with(ResponseTemplate::new(200).set_body_json(json!({"response":{
        "responseId":"r","candidates":[{"content":{"parts":[{"text":"前 "},{"text":"答案"}]},"finishReason":"STOP",
        "groundingMetadata":{"webSearchQueries":["你好"],"groundingChunks":[{"web":{"uri":"https://example.org","title":"来源"}}],
        "groundingSupports":[{"segment":{"partIndex":1,"endIndex":6},"groundingChunkIndices":[0]}]}}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2}}}))).expect(1).mount(&server).await;
    let mut stream = fixture
        .provider
        .clone()
        .execute(
            ProviderRequest::new(op, candidate.clone()),
            context(frozen_profile(), CancellationToken::new()),
        )
        .await
        .unwrap();
    let mut wire = Vec::new();
    while let Some(event) = stream.next().await {
        let event = event.unwrap();
        let terminal = event
            .canonical_facts()
            .iter()
            .any(|f| matches!(f, GatewayEvent::Completed(_)));
        for translated in stream.translate_native_response(event, terminal).unwrap() {
            if let Some(frame) = translated.wire_event() {
                assert_eq!(frame.data()["type"] == "response.completed", terminal);
                wire.push(frame.data().clone());
            }
        }
    }
    let sent = server.received_requests().await.unwrap();
    let body: serde_json::Value = sent.last().unwrap().body_json().unwrap();
    assert_eq!(
        body["request"]["systemInstruction"],
        json!({
            "parts":[{"text":"Search the web for the query and return a concise answer grounded in the sources."}]
        })
    );
    for (i, event) in wire.iter().enumerate() {
        assert_eq!(event["sequence_number"], i)
    }
    let response = &wire.last().unwrap()["response"];
    assert_eq!(response["model"], "fixture-model");
    assert_eq!(response["usage"]["total_tokens"], 7);
    let output = &response["output"];
    assert_eq!(
        output[0]["action"]["sources"][0]["url"],
        "https://example.org"
    );
    let citation = &output[1]["content"][0]["annotations"][0];
    assert_eq!(citation["start_index"], 2);
    assert_eq!(citation["end_index"], 4);
    assert_eq!(citation["url"], "https://example.org");
    assert!(
        wire.iter()
            .any(|v| v["type"] == "response.output_text.annotation.added"
                && &v["annotation"] == citation)
    );
}
