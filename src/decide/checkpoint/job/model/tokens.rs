//! CPU vocabulary-only measurement; no weights, context, network or label reader.
use super::*;
#[derive(Serialize, Deserialize)]
pub struct ItemCount {
    pub item_id: String,
    pub request_sha256: String,
    pub questions: BTreeMap<String, u64>,
    pub decision_tokens: BTreeMap<String, u64>,
    pub option_counts: BTreeMap<String, u64>,
}
#[derive(Serialize, Deserialize)]
pub struct Counts {
    pub schema: String,
    pub bundle_sha256: String,
    pub items: Vec<ItemCount>,
    pub max_prompt_tokens: u64,
    pub max_request_tokens: u64,
    pub max_decision_tokens: u64,
    pub total_500_tokens: u64,
    pub context: u64,
    pub parallel: u64,
    pub batch: u64,
    pub ubatch: u64,
    pub per_call_seconds: u64,
}
impl Counts {
    pub fn validate(&self, bundle: &Bundle, bundle_hash: &str) -> Result<()> {
        if self.schema != "lorengine.token-counts/v2"
            || self.bundle_sha256 != bundle_hash
            || self.items.len() != bundle.items.len()
            || self.items.is_empty()
        {
            return Err(invalid());
        }
        let mut largest = 0;
        let mut request_max = 0;
        let mut decision_max = 0;
        for (i, item) in self.items.iter().zip(&bundle.items) {
            let req = request(item)?;
            if i.item_id != item.id
                || i.request_sha256 != hash(&serde_json::to_vec(&req)?)
                || i.questions
                    .keys()
                    .ne(req["questions"].as_object().ok_or_else(invalid)?.keys())
                || i.questions.values().any(|n| *n == 0 || *n > 262144)
            {
                return Err(invalid());
            }
            if i.decision_tokens.keys().ne(i.questions.keys())
                || i.option_counts.keys().ne(i.questions.keys())
            {
                return Err(invalid());
            }
            for (key, q) in req["questions"].as_object().ok_or_else(invalid)? {
                let options = q["criteria"].as_object().ok_or_else(invalid)?.len() as u64;
                if i.option_counts[key] != options
                    || i.decision_tokens[key] == 0
                    || i.decision_tokens[key] > i.questions[key]
                {
                    return Err(invalid());
                }
            }
            decision_max = decision_max.max(*i.decision_tokens.values().max().ok_or_else(invalid)?);
            largest = largest.max(*i.questions.values().max().ok_or_else(invalid)?);
            request_max = request_max.max(i.questions.values().sum::<u64>());
        }
        let total = (0..500)
            .map(|i| {
                self.items[i % self.items.len()]
                    .questions
                    .values()
                    .sum::<u64>()
            })
            .sum::<u64>();
        if self.max_prompt_tokens != largest
            || self.max_request_tokens != request_max
            || self.total_500_tokens != total
            || self.parallel != 3
            || self.context != self.parallel * (largest + 256).next_power_of_two()
            || self.max_decision_tokens != decision_max
            || self.batch != decision_max.next_power_of_two().max(512)
            || self.ubatch != self.batch
            || self.per_call_seconds != (10 + request_max.div_ceil(500)).max(30)
            || self.context / self.parallel > 262144
        {
            return Err(invalid());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
struct QuestionCount {
    tokens: u64,
    decision_tokens: u64,
    options: u64,
}
pub fn freeze(bundle_path: &Path, bundle_hash: &str, helper: &Path, out: &Path) -> Result<Counts> {
    if out.exists() {
        return Err(failed("output_exists"));
    }
    let bundle = load_bundle(bundle_path, bundle_hash)?;
    let requests = bundle
        .items
        .iter()
        .map(request)
        .collect::<Result<Vec<_>>>()?;
    let mut child = Command::new("/usr/bin/python")
        .arg(helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| invalid())?;
    let input = serde_json::to_vec(&requests)?;
    // Writer runs concurrently so neither pipe can deadlock on a large private input.
    let mut pipe = child.stdin.take().ok_or_else(invalid)?;
    let writer = std::thread::spawn(move || pipe.write_all(&input));
    let output = child.wait_with_output().map_err(|_| invalid())?;
    writer
        .join()
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?;
    if !output.status.success() || output.stdout.len() > 1024 * 1024 {
        return Err(invalid());
    }
    let measured: Vec<BTreeMap<String, QuestionCount>> = serde_json::from_slice(&output.stdout)?;
    if measured.len() != bundle.items.len() {
        return Err(invalid());
    }
    let items = bundle
        .items
        .iter()
        .zip(measured)
        .zip(requests)
        .map(|((i, questions), req)| {
            Ok(ItemCount {
                item_id: i.id.clone(),
                request_sha256: hash(&serde_json::to_vec(&req)?),
                questions: questions
                    .iter()
                    .map(|(k, v)| (k.clone(), v.tokens))
                    .collect(),
                decision_tokens: questions
                    .iter()
                    .map(|(k, v)| (k.clone(), v.decision_tokens))
                    .collect(),
                option_counts: questions
                    .iter()
                    .map(|(k, v)| (k.clone(), v.options))
                    .collect(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let largest = items
        .iter()
        .flat_map(|i| i.questions.values())
        .copied()
        .max()
        .ok_or_else(invalid)?;
    let request_max = items
        .iter()
        .map(|i| i.questions.values().sum::<u64>())
        .max()
        .ok_or_else(invalid)?;
    let decision_max = items
        .iter()
        .flat_map(|i| i.decision_tokens.values())
        .copied()
        .max()
        .ok_or_else(invalid)?;
    let counts = Counts {
        schema: "lorengine.token-counts/v2".into(),
        bundle_sha256: bundle_hash.into(),
        total_500_tokens: (0..500)
            .map(|i| items[i % items.len()].questions.values().sum::<u64>())
            .sum(),
        items,
        max_prompt_tokens: largest,
        max_request_tokens: request_max,
        max_decision_tokens: decision_max,
        context: 3 * (largest + 256).next_power_of_two(),
        parallel: 3,
        batch: decision_max.next_power_of_two().max(512),
        ubatch: decision_max.next_power_of_two().max(512),
        per_call_seconds: (10 + request_max.div_ceil(500)).max(30),
    };
    counts.validate(&bundle, bundle_hash)?;
    write_new(out, &serde_json::to_vec_pretty(&counts)?)?;
    Ok(counts)
}
