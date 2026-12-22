//! 账号保护的任意错误规则、缺失语义与匹配资源上限

use gateway_core::account::*;

fn sample_rule(id: &str, name: &str, conditions: Vec<AccountErrorCondition>) -> AccountErrorRule {
    AccountErrorRule {
        id: id.into(),
        name: name.into(),
        conditions,
    }
}

fn sample_group(id: &str, name: &str, rules: Vec<AccountErrorRule>) -> AccountErrorProtectionGroup {
    AccountErrorProtectionGroup {
        id: id.into(),
        name: name.into(),
        enabled: true,
        rules,
        threshold: 2,
        window_seconds: 60,
        duration_seconds: 300,
        probe_enabled: true,
        probe_model: None,
    }
}

fn sample_policy() -> AccountErrorProtection {
    serde_json::from_value(serde_json::json!({
        "enabled": true,
        "groups": [{
            "id": "group-a",
            "name": "策略组 A",
            "enabled": true,
            "threshold": 2,
            "windowSeconds": 60,
            "durationSeconds": 300,
            "probeEnabled": true,
            "probeModel": null,
            "rules": [{
                "id": "custom-code",
                "name": "自定义拒绝",
                "conditions": [
                    {"field":"provider","operator":"equals","values":["vendor"],"ignoreCase":false},
                    {"field":"status","operator":"equals","values":["400","409"],"ignoreCase":false},
                    {"field":"code","operator":"equals","values":["plain_custom_error"],"ignoreCase":true}
                ]
            }]
        }]
    }))
    .unwrap()
}

fn facts() -> AccountErrorFacts<'static> {
    AccountErrorFacts {
        provider: "vendor",
        status: Some(400),
        code: Some(" PLAIN_CUSTOM_ERROR "),
        error_type: None,
        message: Some("anything"),
    }
}

#[test]
fn rules_share_or_candidates_and_require_every_condition() {
    let mut policy = sample_policy();
    policy.groups[0].rules.push(AccountErrorRule {
        id: "message".into(),
        name: "消息片段".into(),
        conditions: vec![AccountErrorCondition {
            field: AccountErrorField::Message,
            operator: AccountErrorOperator::Contains,
            values: vec![Some("THING".into())],
            ignore_case: true,
        }],
    });
    assert!(policy.validate().is_ok());
    let compiled = policy.compile();
    let groups = compiled.matching_groups(facts());
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].group_id, "group-a");
    assert_eq!(groups[0].rules.len(), 2);
    assert_eq!(groups[0].rules[0].group_id.as_deref(), Some("group-a"));
    assert_eq!(groups[0].rules[0].group_name.as_deref(), Some("策略组 A"));
    assert_eq!(compiled.matching_rules(facts()).len(), 2);
    assert_eq!(
        compiled
            .matching_rules(AccountErrorFacts {
                status: Some(401),
                ..facts()
            })
            .len(),
        1
    );
    assert_eq!(
        compiled
            .matching_rules(AccountErrorFacts {
                provider: "elsewhere",
                message: None,
                ..facts()
            })
            .len(),
        0
    );
}

#[test]
fn absent_empty_and_case_are_explicit() {
    let mut policy = sample_policy();
    policy.groups[0].rules[0].conditions = vec![AccountErrorCondition {
        field: AccountErrorField::Type,
        operator: AccountErrorOperator::Equals,
        values: vec![None],
        ignore_case: false,
    }];
    assert_eq!(policy.matching_rules(facts()).len(), 1);
    assert!(
        policy
            .matching_rules(AccountErrorFacts {
                error_type: Some(""),
                ..facts()
            })
            .is_empty()
    );
    policy.groups[0].rules[0].conditions[0].values = vec![Some("".into())];
    assert!(policy.matching_rules(facts()).is_empty());
    assert_eq!(
        policy
            .matching_rules(AccountErrorFacts {
                error_type: Some("  "),
                ..facts()
            })
            .len(),
        1
    );
}

#[test]
fn message_contains_is_bounded_but_equals_uses_complete_trimmed_value() {
    let mut policy = sample_policy();
    policy.groups[0].rules[0].conditions = vec![AccountErrorCondition {
        field: AccountErrorField::Message,
        operator: AccountErrorOperator::Contains,
        values: vec![Some("tail".into())],
        ignore_case: false,
    }];
    let long = format!("{}tail", "x".repeat(8192));
    assert!(
        policy
            .matching_rules(AccountErrorFacts {
                message: Some(&long),
                ..facts()
            })
            .is_empty()
    );
    let unicode = format!("{}tail", "界".repeat(2730));
    assert!(
        policy
            .matching_rules(AccountErrorFacts {
                message: Some(&unicode),
                ..facts()
            })
            .is_empty()
    );
    policy.groups[0].rules[0].conditions[0].operator = AccountErrorOperator::Equals;
    let padded = format!("{}tail", " ".repeat(9000));
    assert_eq!(
        policy
            .matching_rules(AccountErrorFacts {
                message: Some(&padded),
                ..facts()
            })
            .len(),
        1
    );
    let full = format!("tail{}", "x".repeat(8192));
    assert!(
        policy
            .matching_rules(AccountErrorFacts {
                message: Some(&full),
                ..facts()
            })
            .is_empty()
    );
}

#[test]
fn validation_rejects_broad_rules_and_excessive_text() {
    let mut policy = sample_policy();
    policy.groups[0].rules[0].conditions.truncate(1);
    assert!(policy.validate().is_err());
    let mut policy = sample_policy();
    policy.groups[0].rules[0].conditions = vec![AccountErrorCondition {
        field: AccountErrorField::Message,
        operator: AccountErrorOperator::Contains,
        values: vec![None],
        ignore_case: false,
    }];
    assert!(policy.validate().is_err());
    policy.groups[0].rules[0].conditions[0].values = vec![Some(" ".into())];
    assert!(policy.validate().is_err());
    policy.groups[0].rules[0].conditions[0].values = vec![Some("x".repeat(1000)); 16];
    policy.groups[0].rules[0].conditions = vec![policy.groups[0].rules[0].conditions[0].clone(); 4];
    assert!(policy.validate().is_ok());
    let condition = policy.groups[0].rules[0].conditions[0].clone();
    policy.groups[0].rules[0].conditions.push(condition);
    assert!(policy.validate().is_err());
}

#[test]
fn policy_fingerprint_tracks_every_semantic_setting() {
    let policy = sample_policy();
    assert_eq!(policy.fingerprint(), policy.compile().fingerprint());
    let mut changed = policy.clone();
    changed.enabled = false;
    assert_ne!(policy.fingerprint(), changed.fingerprint());
    let mut changed = policy.clone();
    changed.groups[0].rules[0].conditions[0].ignore_case = true;
    assert_ne!(policy.fingerprint(), changed.fingerprint());
    assert_ne!(
        policy.groups[0].fingerprint(),
        changed.groups[0].fingerprint()
    );
    let mut changed = policy.clone();
    changed.groups[0].probe_model = Some("probe-model".into());
    assert_ne!(policy.fingerprint(), changed.fingerprint());
}

#[test]
fn legacy_policy_json_deserializes_to_groups_and_rejects_mixed_formats() {
    let empty: AccountErrorProtection = serde_json::from_value(serde_json::json!({
        "enabled": false,
        "rules": [],
        "threshold": 12,
        "windowSeconds": 600,
        "durationSeconds": 7200,
        "probeEnabled": true,
        "probeModel": null
    }))
    .unwrap();
    assert!(!empty.enabled);
    assert!(empty.groups.is_empty());
    assert!(empty.validate().is_ok());

    let single: AccountErrorProtection = serde_json::from_value(serde_json::json!({
        "enabled": true,
        "rules": [{
            "id": "r1",
            "name": "规则一",
            "conditions": [{"field":"code","operator":"equals","values":["err_1"],"ignoreCase":false}]
        }],
        "threshold": 1,
        "windowSeconds": 120,
        "durationSeconds": 600,
        "probeEnabled": false,
        "probeModel": "gpt-probe"
    }))
    .unwrap();
    assert!(single.enabled);
    assert_eq!(single.groups.len(), 1);
    assert_eq!(single.groups[0].id, "default");
    assert_eq!(single.groups[0].name, "默认策略组");
    assert!(single.groups[0].enabled);
    assert_eq!(single.groups[0].threshold, 1);
    assert_eq!(single.groups[0].probe_model.as_deref(), Some("gpt-probe"));
    assert!(single.validate().is_ok());

    let mixed = serde_json::json!({
        "enabled": true,
        "groups": [],
        "rules": [],
        "threshold": 2,
        "windowSeconds": 60,
        "durationSeconds": 300,
        "probeEnabled": true,
        "probeModel": null
    });
    assert!(serde_json::from_value::<AccountErrorProtection>(mixed).is_err());

    let legacy_match: AccountProtectionMatch =
        serde_json::from_value(serde_json::json!({"id": "r1", "name": "规则"})).unwrap();
    assert_eq!(legacy_match.group_id, None);
    assert_eq!(legacy_match.group_name, None);
}

#[test]
fn multi_group_validation_and_matching_enforce_limits_and_enabled_flags() {
    let mut policy = sample_policy();
    policy.groups[0].threshold = 1;
    assert!(policy.validate().is_ok());
    policy.groups[0].threshold = 0;
    assert!(policy.validate().is_err());

    // 总开关开启时至少需要一个启用的策略组
    let mut no_enabled = sample_policy();
    no_enabled.groups[0].enabled = false;
    assert!(no_enabled.validate().is_err());
    // 禁用组仍须满足自身字段合法性
    no_enabled.enabled = false;
    assert!(no_enabled.validate().is_ok());
    no_enabled.groups[0].threshold = 0;
    assert!(no_enabled.validate().is_err());

    // 组 ID 重复被拒绝，不同组允许相同规则 ID
    let mut dup_group = sample_policy();
    let second = dup_group.groups[0].clone();
    dup_group.groups.push(second);
    assert!(dup_group.validate().is_err());
    dup_group.groups[1].id = "group-b".into();
    assert!(dup_group.validate().is_ok());

    // 总规则数上限 64
    let base_rule = sample_rule(
        "r",
        "规则",
        vec![AccountErrorCondition {
            field: AccountErrorField::Code,
            operator: AccountErrorOperator::Equals,
            values: vec![Some("err".into())],
            ignore_case: false,
        }],
    );
    let make_rules = |count: usize| {
        (0..count)
            .map(|i| {
                let mut r = base_rule.clone();
                r.id = format!("r-{i}");
                r
            })
            .collect::<Vec<_>>()
    };
    let mut rule_limit = AccountErrorProtection {
        enabled: true,
        groups: vec![
            sample_group("g1", "组 1", make_rules(32)),
            sample_group("g2", "组 2", make_rules(32)),
        ],
    };
    assert!(rule_limit.validate().is_ok());
    rule_limit
        .groups
        .push(sample_group("g3", "组 3", make_rules(1)));
    assert!(rule_limit.validate().is_err());

    // 总文本字节数上限 65536
    let mut big_group = sample_group("g1", "组 1", vec![base_rule.clone()]);
    big_group.rules[0].conditions = vec![
        AccountErrorCondition {
            field: AccountErrorField::Message,
            operator: AccountErrorOperator::Contains,
            values: vec![Some("a".repeat(1024)); 16],
            ignore_case: false,
        };
        4
    ];
    let byte_limit = AccountErrorProtection {
        enabled: true,
        groups: vec![big_group],
    };
    assert!(byte_limit.validate().is_err());

    // 停用组不参与运行时匹配
    let mut matching = sample_policy();
    let mut disabled = matching.groups[0].clone();
    disabled.id = "group-disabled".into();
    disabled.enabled = false;
    matching.groups.push(disabled);
    let matched = matching.matching_groups(facts());
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].group_id, "group-a");
}
