//! Booking requires a completed CPU rehearsal of synthetic counterparts of the frozen requests.
use super::*;
fn words(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.split_ascii_whitespace().next() == Some("warm")
            && s.split_ascii_whitespace().all(|w| w == "warm")
    })
}
pub(super) fn validate(
    bundle: &Bundle,
    counts: &tokens::Counts,
    fixtures: &Value,
    cpu: &Value,
    fixture_hash: &str,
) -> Result<()> {
    let fail = || failed("cpu_rehearsal_required");
    let cases = fixtures.as_array().ok_or_else(fail)?;
    let measured = cpu["cases"].as_array().ok_or_else(fail)?;
    let first = bundle.items.len().min(10);
    if cases.len() < first
        || cases.len() != measured.len()
        || cpu["mode"] != "cpu"
        || cpu["batch"] != counts.batch
        || cpu["ubatch"] != counts.ubatch
        || cpu["owned_server_reaped"] != true
        || cpu["fixtures_sha256"] != fixture_hash
        || !cpu["failure_class"].is_null()
    {
        return Err(fail());
    }
    let slots = cpu["parallel"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(fail)?;
    let capacity = cpu["context"].as_u64().ok_or_else(fail)? / slots;
    if slots != counts.parallel
        || cpu["context"] != counts.context
        || capacity < counts.max_prompt_tokens
    {
        return Err(fail());
    }
    let largest = counts
        .items
        .iter()
        .enumerate()
        .max_by_key(|(_, i)| i.questions.values().sum::<u64>())
        .map(|(n, _)| n)
        .ok_or_else(fail)?;
    let mut seen = BTreeSet::new();
    for (position, (case, result)) in cases.iter().zip(measured).enumerate() {
        let index = case["source_index"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n < bundle.items.len())
            .ok_or_else(fail)?;
        if position < first && index != position
            || !seen.insert(index)
            || case["id"] != result["id"]
            || result["http_status"] != 200
            || result["error_class"] != "ok"
        {
            return Err(fail());
        }
        let req = request(&bundle.items[index])?;
        let q = case["request"]["questions"].as_object().ok_or_else(fail)?;
        if !words(&case["request"]["state"])
            || q.keys()
                .ne(req["questions"].as_object().ok_or_else(fail)?.keys())
        {
            return Err(fail());
        }
        for (key, question) in q {
            let options = question["criteria"].as_object().ok_or_else(fail)?;
            let meta = &case["measurements"][key];
            if question["type"] != "choice"
                || !words(&question["instructions"])
                || options.values().any(|v| !words(v))
                || options.keys().ne(req["questions"][key]["criteria"]
                    .as_object()
                    .ok_or_else(fail)?
                    .keys())
                || meta["tokens"] != counts.items[index].questions[key]
                || meta["decision_tokens"] != counts.items[index].decision_tokens[key]
                || meta["options"] != counts.items[index].option_counts[key]
            {
                return Err(fail());
            }
        }
    }
    if !seen.contains(&largest) {
        return Err(fail());
    }
    Ok(())
}
