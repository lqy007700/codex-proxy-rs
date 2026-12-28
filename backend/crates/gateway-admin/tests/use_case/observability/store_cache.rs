//! 观测缓存淘汰与并发刷新保护测试

use super::*;

#[tokio::test(start_paused = true)]
async fn cache_pressure_keeps_in_flight_queries_with_the_same_timestamp_as_idle_entries() {
    let range = observation_range(Utc::now());
    let store = Arc::new(FixtureObservabilityStore::new(range));
    let services = observability_services(store.clone()).await;
    let service = services.observability();
    let summary = |index| {
        service.usage_summary(
            range,
            UsageFilter {
                client_api_key_ref: Some(format!("key-{index}")),
                ..Default::default()
            },
        )
    };
    // 同一时刻存在多个最旧条目，其中一个仍在刷新
    for index in 0..63 {
        summary(index).await.unwrap();
    }
    store.set_dashboard_delay(StdDuration::from_millis(20));
    let mut refreshing = std::pin::pin!(summary(63));
    assert!(futures::poll!(refreshing.as_mut()).is_pending());
    store.set_dashboard_delay(StdDuration::ZERO);
    summary(64).await.unwrap();
    let (first, second) = tokio::join!(refreshing, summary(63));
    first.unwrap();
    second.unwrap();
    assert_eq!(store.usage_summary_filters.lock().unwrap().len(), 65);
}
