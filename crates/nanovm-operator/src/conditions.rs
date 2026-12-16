//! Status condition bookkeeping shared by both controllers.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};

pub fn now() -> Time {
    Time(k8s_openapi::jiff::Timestamp::now())
}

/// Sets a condition, bumping `lastTransitionTime` only when `status`
/// actually flips. This keeps status writes idempotent so reconciling an
/// unchanged object does not trigger a write (and a watch event) every pass.
pub fn set_condition(
    conds: &mut Vec<Condition>,
    type_: &str,
    status: bool,
    reason: &str,
    message: impl Into<String>,
    generation: Option<i64>,
    at: &Time,
) {
    let status = if status { "True" } else { "False" };
    let message = message.into();
    if let Some(c) = conds.iter_mut().find(|c| c.type_ == type_) {
        if c.status != status {
            c.last_transition_time = at.clone();
        }
        c.status = status.into();
        c.reason = reason.into();
        c.message = message;
        c.observed_generation = generation;
    } else {
        conds.push(Condition {
            type_: type_.into(),
            status: status.into(),
            reason: reason.into(),
            message,
            observed_generation: generation,
            last_transition_time: at.clone(),
        });
    }
}

pub fn is_true(conds: &[Condition], type_: &str) -> bool {
    conds.iter().any(|c| c.type_ == type_ && c.status == "True")
}
