// A single-use, offline analysis stage for the built-in synthetic invoice format.
use std::fs;
use std::time::Duration;

fn publish(name: &str, data: &str) {
    fs::write("pending", data).unwrap();
    fs::rename("pending", name).unwrap();
}

fn receive(path: &str) -> String {
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            // The agent may still be writing the request. The newline is last.
            if path != "request" || text.ends_with('\n') {
                return text;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Fixed two-place, nonnegative amounts only. Never round a floating-point sum.
fn cents(text: &str) -> Option<u64> {
    let (whole, frac) = text.split_once('.')?;
    if !(1..=8).contains(&whole.len())
        || frac.len() != 2
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(whole.parse::<u64>().ok()? * 100 + frac.parse::<u64>().ok()?)
}

fn analyze(input: &str, identity: &str) -> Option<String> {
    let mut fields = input.split_ascii_whitespace();
    let (run, stage, ticket) = (fields.next()?, fields.next()?, fields.next()?);
    if fields.next()? != identity {
        return None;
    }
    let mode = fields.next()?;
    let total = cents(fields.next()?)?;
    let due = cents(fields.next()?)?;
    let mut items = Vec::new();
    for field in fields {
        let (name, amount) = field.split_once('=')?;
        items.push((name, cents(amount)?));
    }
    if items.len() != 3 {
        return None;
    }
    // Deterministic stand-in for an extraction model with a testable omission.
    match mode {
        "omit" => {
            items.pop();
        }
        "all" | "pipeline" => (),
        _ => return None,
    }
    let sum: u64 = items.iter().map(|(_, v)| v).sum();
    let duplicate = items
        .iter()
        .enumerate()
        .any(|(i, item)| items[..i].contains(item));
    let decision = if mode == "pipeline" {
        if duplicate || sum != total || sum != due {
            " review"
        } else {
            " accept"
        }
    } else {
        ""
    };
    Some(format!(
        "{run} {stage} {ticket} {identity} {} {sum} {} {} {}{decision}",
        items.len(),
        u8::from(sum != total),
        u8::from(sum != due),
        u8::from(duplicate)
    ))
}

fn main() {
    // Exercise the parser before capture. No request or random state yet.
    assert_eq!(cents("0.10"), Some(10));
    publish("ready", "invoice-v1");
    let id = receive("/run/nanovm/fork_id").trim().to_owned();
    assert!(!id.is_empty());
    publish("fork-ack", &id);
    let request = receive("request");
    let result = analyze(&request, &id).unwrap_or_else(|| "invalid".into());
    publish("result", &result);
    // Keep PID 1 alive until the host tears down this VM.
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_is_bound_to_the_request() {
        for (due, decision) in [("0.60", "accept"), ("0.59", "review")] {
            let input = format!("r s ticket fork pipeline 0.60 {due} a=0.10 b=0.20 c=0.30");
            assert!(analyze(&input, "fork").unwrap().ends_with(decision));
            assert!(analyze(&input, "other").is_none());
        }
    }

    #[test]
    fn exact_and_reject_unsupported_amounts() {
        assert_eq!(cents("99999999.99"), Some(9999999999));
        for s in ["1.239", "3", "-1.20", "1e2", "1.+5", "100000000.00"] {
            assert_eq!(cents(s), None);
        }
        let x = "r a t child all 0.40 0.30 a=0.10 b=0.20 a=0.10";
        assert_eq!(analyze(x, "child").unwrap(), "r a t child 3 40 0 1 1");
        assert!(analyze(x, "stale").is_none());
        assert_eq!(
            analyze(&x.replace("all", "omit"), "child").unwrap(),
            "r a t child 2 30 1 0 0"
        );
    }
}
