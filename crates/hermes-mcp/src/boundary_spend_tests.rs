use super::*;

fn budget(limit: f64) -> SpendBudget {
    let costs = HashMap::from([("render".to_string(), 20.0), ("free".to_string(), 0.0)]);
    SpendBudget::new(costs, limit, "credits")
}

#[test]
fn decimal_limits_reject_only_the_first_excess_call() {
    let costs = HashMap::from([("render".to_string(), 0.1)]);
    let small = SpendBudget::new(costs, 0.3, "credits");
    for _ in 0..3 {
        small.reserve("srv", "render").unwrap();
    }
    assert_eq!(small.spent(), 0.3);
    assert!(small.reserve("srv", "render").is_err());
    let large = SpendBudget::new(
        HashMap::from([("render".to_string(), 1.0)]),
        1e16,
        "credits",
    );
    large.add(1e16).unwrap();
    assert!(large.reserve("srv", "render").is_err());
    for cost in [1e-19, 1e21, -1.0, f64::NAN] {
        let invalid = SpendBudget::new(
            HashMap::from([("render".to_string(), cost)]),
            0.0,
            "credits",
        );
        assert!(invalid.reserve("srv", "render").is_err());
        assert_eq!(invalid.spent(), 0.0);
    }
}

#[test]
fn clients_sharing_a_budget_cannot_both_take_the_last_call() {
    let budget = budget(20.0);
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let reserve = || {
            start.wait();
            budget.reserve("srv", "render").is_ok()
        };
        let peer = scope.spawn(reserve);
        assert_ne!(reserve(), peer.join().unwrap());
    });
    assert_eq!(budget.spent(), 20.0);
}

#[test]
fn spend_budget_counts_only_what_is_added() {
    let budget = budget(0.0);
    assert_eq!(budget.spent(), 0.0);
    assert_eq!(budget.check("srv", "render").unwrap(), 20.0);
    assert_eq!(budget.spent(), 0.0);
    budget.add(20.0).unwrap();
    budget.add(2.5).unwrap();
    assert_eq!(budget.spent(), 22.5);
}

#[test]
fn spend_budget_without_a_limit_never_refuses() {
    let budget = budget(0.0);
    budget.add(1_000_000.0).unwrap();
    assert_eq!(budget.check("srv", "render").unwrap(), 20.0);
}

#[test]
fn spend_budget_allows_a_call_that_reaches_the_limit_exactly() {
    let budget = budget(30.0);
    budget.add(10.0).unwrap();
    assert_eq!(budget.check("srv", "render").unwrap(), 20.0);
}

#[test]
fn spend_budget_refuses_a_call_that_would_pass_the_limit() {
    let budget = budget(30.0);
    budget.add(10.5).unwrap();
    let err = budget.check("srv", "render").unwrap_err();
    assert_eq!(
        err.to_string(),
        ToolError::ExecutionFailed(
            "MCP tool 'render' on server 'srv' refused: it costs 20 credits and 10.5 credits is already spent, which would pass the spend limit of 30 credits".into()
        )
        .to_string()
    );
    assert_eq!(budget.spent(), 10.5);
}

#[test]
fn spend_budget_charges_nothing_for_tools_without_a_cost() {
    let budget = budget(30.0);
    budget.add(30.0).unwrap();
    assert_eq!(budget.check("srv", "free").unwrap(), 0.0);
    assert_eq!(budget.check("srv", "unlisted").unwrap(), 0.0);
    assert!(budget.check("srv", "render").is_err());
}
