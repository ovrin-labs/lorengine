//! What a prompt is about, and whether a stored passage is about the same thing.
//!
//! Principles (the rule): an item is attached only when it is about the prompt's subject, and a
//! prompt with no subject attaches nothing; tone and filler words (swearing, insults, generic verbs,
//! "please", "now") never count as matches, in the prompt or in stored text; spacing and joining
//! variants of a word are one subject ("sim linking" ~ "symlink", "set up" ~ "setup").
//! The word lists, the light stemmer and the floors below are today's technique and settings.
use std::collections::BTreeSet;

/// Words that never name a subject: function words, pronouns, generic verbs, time and filler words,
/// politeness and discourse words, contraction fragments (today's list).
const FILLER: &[&str] = &[
    // function words and pronouns
    "a",
    "an",
    "the",
    "and",
    "or",
    "but",
    "if",
    "of",
    "to",
    "in",
    "on",
    "at",
    "by",
    "for",
    "with",
    "without",
    "from",
    "into",
    "onto",
    "out",
    "up",
    "down",
    "over",
    "under",
    "off",
    "as",
    "because",
    "since",
    "while",
    "until",
    "through",
    "about",
    "against",
    "between",
    "during",
    "per",
    "via",
    "either",
    "neither",
    "nor",
    "yet",
    "whether",
    "like",
    "unless",
    "though",
    "although",
    "than",
    "then",
    "so",
    "too",
    "i",
    "me",
    "my",
    "mine",
    "myself",
    "you",
    "your",
    "yours",
    "yourself",
    "yourselves",
    "he",
    "him",
    "his",
    "she",
    "her",
    "hers",
    "it",
    "its",
    "itself",
    "we",
    "us",
    "our",
    "ours",
    "ourselves",
    "they",
    "them",
    "their",
    "theirs",
    "themselves",
    "this",
    "that",
    "these",
    "those",
    "who",
    "whom",
    "whose",
    "which",
    "what",
    "when",
    "where",
    "why",
    "how",
    "whatever",
    "whoever",
    "there",
    "here",
    "am",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "have",
    "has",
    "had",
    "having",
    "will",
    "would",
    "shall",
    "should",
    "can",
    "could",
    "may",
    "might",
    "must",
    "ought",
    "do",
    "does",
    "did",
    "done",
    "doing",
    "don",
    "didn",
    "doesn",
    "isn",
    "wasn",
    "aren",
    "weren",
    "won",
    "wouldn",
    "couldn",
    "shouldn",
    "hasn",
    "haven",
    "hadn",
    "ain",
    "ll",
    "re",
    "ve",
    "im",
    "ive",
    "id",
    "youre",
    "dont",
    "cant",
    "wont",
    "didnt",
    "isnt",
    "wasnt",
    "thats",
    "whats",
    "its",
    "lets",
    "gonna",
    "wanna",
    "gotta",
    // generic verbs
    "tell",
    "told",
    "telling",
    "explain",
    "explained",
    "show",
    "shows",
    "shown",
    "showed",
    "showing",
    "look",
    "looks",
    "looked",
    "looking",
    "make",
    "makes",
    "made",
    "making",
    "get",
    "gets",
    "got",
    "getting",
    "gotten",
    "go",
    "goes",
    "going",
    "gone",
    "went",
    "take",
    "takes",
    "took",
    "taking",
    "taken",
    "give",
    "gives",
    "gave",
    "given",
    "giving",
    "put",
    "puts",
    "run",
    "runs",
    "ran",
    "running",
    "want",
    "wants",
    "wanted",
    "need",
    "needs",
    "needed",
    "know",
    "knows",
    "knew",
    "known",
    "think",
    "thinks",
    "thought",
    "see",
    "sees",
    "saw",
    "seen",
    "say",
    "says",
    "said",
    "saying",
    "ask",
    "asks",
    "asked",
    "asking",
    "answer",
    "answers",
    "answered",
    "continue",
    "continued",
    "stop",
    "stopped",
    "start",
    "started",
    "finish",
    "finished",
    "keep",
    "keeps",
    "kept",
    "try",
    "tries",
    "tried",
    "trying",
    "use",
    "used",
    "using",
    "let",
    "letting",
    "come",
    "comes",
    "came",
    "coming",
    "mean",
    "means",
    "meant",
    "happen",
    "happens",
    "happened",
    "happening",
    "find",
    "found",
    "help",
    "call",
    "called",
    "seem",
    "seems",
    "seemed",
    "act",
    "acting",
    "acted",
    "pass",
    "passing",
    "jump",
    "jumped",
    "present",
    "presented",
    "push",
    "pushing",
    "pushed",
    "read",
    "reading",
    "remove",
    "removed",
    "lie",
    "lying",
    "lied",
    "care",
    "accomplish",
    "accomplished",
    "work",
    "works",
    "worked",
    "working",
    "reach",
    "reaching",
    "reached",
    "handle",
    "deal",
    "understand",
    "talk",
    "talking",
    "discuss",
    "wait",
    "waiting",
    "leave",
    // time, degree and filler words
    "now",
    "today",
    "yesterday",
    "tomorrow",
    "tonight",
    "just",
    "right",
    "moment",
    "still",
    "already",
    "again",
    "really",
    "actually",
    "literally",
    "very",
    "even",
    "also",
    "instead",
    "first",
    "firstly",
    "secondly",
    "second",
    "last",
    "previous",
    "previously",
    "suddenly",
    "quickly",
    "carefully",
    "essentially",
    "plainly",
    "simply",
    "basically",
    "yes",
    "no",
    "not",
    "ok",
    "okay",
    "good",
    "great",
    "fine",
    "man",
    "dude",
    "thing",
    "things",
    "something",
    "anything",
    "everything",
    "nothing",
    "someone",
    "anyone",
    "everyone",
    "nobody",
    "way",
    "lot",
    "lots",
    "time",
    "times",
    "day",
    "days",
    "long",
    "much",
    "many",
    "more",
    "most",
    "less",
    "some",
    "any",
    "all",
    "every",
    "each",
    "other",
    "another",
    "same",
    "own",
    "after",
    "before",
    "ever",
    "never",
    "always",
    "sometimes",
    "maybe",
    "perhaps",
    "probably",
    "sure",
    "well",
    "oh",
    "hey",
    "hi",
    "thanks",
    "thank",
    "please",
    "kindly",
    "serious",
    "seriously",
    "question",
    "questions",
    "unreasonably",
    "reasonably",
    "almost",
    "enough",
    "whole",
    "entire",
    "single",
    "plain",
    "obvious",
    "obviously",
    "clear",
    "clearly",
    "supposed",
    "able",
    "only",
    "earlier",
    "past",
    "remember",
    "operator",
    "between",
    "lately",
    "instead",
    "even",
    "slightest",
    "fraction",
    "percentage",
    "means",
    "end",
    "point",
    "part",
    "kind",
    "sort",
    "bit",
    "little",
    "big",
    "huge",
    "new",
    "old",
    "real",
    "true",
    "false",
    "certain",
    "different",
    "possible",
    "far",
    "soon",
    "late",
    "early",
    "least",
    "less",
    "rather",
    "quite",
    "pretty",
    "such",
    "both",
    "few",
    "several",
    "else",
    "anyway",
    "anyways",
    "otherwise",
    "however",
    "therefore",
    "thus",
    "hence",
    "indeed",
    "currently",
    "already",
    "yet",
    "ago",
    "around",
    "across",
    "above",
    "below",
    "behind",
    "beyond",
    "within",
    "upon",
    "toward",
    "towards",
    "back",
    "away",
    "far",
    "near",
    "next",
    "us",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    // words of talking to an agent about its work, not of the work's subject
    "command",
    "commands",
    "action",
    "actions",
    "step",
    "steps",
    "output",
    "outputs",
    "result",
    "results",
    "message",
    "messages",
    "reply",
    "replies",
    "response",
    "responses",
    "approve",
    "approved",
    "specific",
    "specifically",
    "straight",
    "face",
    "front",
    "together",
    "properly",
    "proper",
    "believe",
    "exactly",
    "totally",
    "completely",
    "absolutely",
    "definitely",
    "certainly",
    "immediately",
    "constantly",
    "continually",
    "perfect",
    "amazing",
    "awesome",
    "nice",
    "bad",
    "worse",
    "worst",
    "better",
    "best",
    "poor",
    "wrong",
    "stuff",
    "problem",
    "problems",
    "reason",
    "reasons",
    "happy",
    "glad",
    "sorry",
    "fast",
    "slow",
    "quick",
    "easy",
    "hard",
    "important",
    "whatever",
    "instead",
    "able",
    "unable",
    "yourselves",
    // the assistant addressed by name is not a subject of the question
    "claude",
    "codex",
    "assistant",
];

/// Two-letter words that name a thing (today's list); other two-letter words are fragments.
const SHORT_SUBJECTS: &[&str] = &[
    "ui", "ux", "gb", "mb", "kb", "tb", "os", "ai", "db", "vm", "qa", "ci", "pr", "ip", "io", "3d",
];

/// Above this weight a word is merely unusual, not more of a subject (today's setting): rare
/// style words ("plethora") never outweigh the thing named.
pub const CONCEPT_CEILING: f32 = 7.0;

/// Swearing and insults: tone, never subject. Words starting with these are tone too.
const TONE_PREFIXES: &[&str] = &[
    "fuck",
    "shit",
    "cunt",
    "retard",
    "bitch",
    "bastard",
    "asshole",
    "bullshit",
    "goddamn",
    "motherf",
    "dumbass",
    "jackass",
    "dipshit",
    "horseshit",
];
const TONE: &[&str] = &[
    "ass",
    "arse",
    "damn",
    "dammit",
    "crap",
    "crappy",
    "piss",
    "pissed",
    "prick",
    "pricks",
    "dick",
    "dicks",
    "moron",
    "morons",
    "idiot",
    "idiots",
    "idiotic",
    "stupid",
    "stupidity",
    "dumb",
    "wtf",
    "omg",
    "christ",
    "jesus",
    "god",
    "hell",
    "bloody",
    "sucks",
    "suck",
    "trash",
    "garbage",
    "sack",
    "rat",
    "liar",
    "liars",
    "lies",
    "pathetic",
    "useless",
    "worthless",
    "incompetent",
    "lazy",
    "ridiculous",
    "insane",
    "terrible",
    "awful",
    "horrible",
    "disgusting",
    "screw",
    "screwed",
    "freaking",
    "frigging",
    "effing",
    "bs",
    "lol",
    "lmao",
    "ugh",
    "argh",
    "jeez",
    "yourself",
    "angry",
    "mad",
];

/// Most subject concepts weighed per prompt (today's setting).
pub const MAX_CONCEPTS: usize = 10;
/// Function words that join the word before them as a verb's particle (today's list).
const PARTICLES: &[&str] = &[
    "up", "in", "on", "out", "off", "over", "down", "back", "through",
];
/// Fewest passages a joined spelling must appear in to stand for the pair (today's setting).
const JOINED_MIN_DOCS: u64 = 3;
/// Most distinct words of one question weighed against a store (today's setting).
pub const WEIGHED_WORDS: usize = 40;
/// A passage must cover at least this share of the prompt's subject weight (today's setting).
pub const SHARE_FLOOR: f32 = 0.4;
/// A one-word subject must be this specific (inverse document frequency, today's setting): a common
/// word alone ("errors", "disk") is no subject to search on.
pub const SINGLE_FLOOR: f32 = 6.0;
/// Below this weight no concept of the prompt is specific enough to search on (today's setting).
pub const SUBJECT_FLOOR: f32 = 2.5;
/// Adjacent word pairs looked up as one word, per prompt (today's setting).
pub const PAIR_LOOKUPS: usize = 64;
/// Stores smaller than this cannot judge how common a word is; their weights are flat.
pub const MIN_STATS_DOCS: u64 = 500;

/// A setting of the day, overridable for measurement (`LORENGINE_HOOK_<NAME>`).
pub fn setting(name: &str, default: f32) -> f32 {
    std::env::var(format!("LORENGINE_HOOK_{name}"))
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(default)
}

/// The words of a text, lowercased, split on everything that is not a letter or digit.
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// True when a word is tone or filler and never names a subject.
pub fn is_filler(word: &str) -> bool {
    (word.chars().count() < 3 && !SHORT_SUBJECTS.contains(&word))
        || word.chars().count() > 40
        || word.chars().all(|c| c.is_ascii_digit())
        || FILLER.contains(&word)
        || TONE.contains(&word)
        || TONE_PREFIXES.iter().any(|p| word.starts_with(p))
}

/// True for swearing and insults.
pub fn is_tone(word: &str) -> bool {
    TONE.contains(&word) || TONE_PREFIXES.iter().any(|p| word.starts_with(p))
}

/// The text as words, without its swearing and insults: what the word and meaning searches read
/// (filler stays; the word search weighs it out by itself).
pub fn without_tone(text: &str) -> String {
    words(text)
        .into_iter()
        .filter(|w| !is_tone(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Words that only steer the work rather than name it (today's list), by kind: handing work over
/// ("execute your directive"), its status ("we hit a limit, now fine", "they're done") and
/// permission ("you're cleared, keep going"). A statement made only of these and filler names no
/// subject and attaches nothing; any other word, a named file or a question makes it one.
const CONTROL: &[&str] = &[
    // hand-over
    "execute",
    "directive",
    "instruction",
    "task",
    "brief",
    "assignment",
    "assign",
    "job",
    "order",
    "handover",
    "hand",
    "proceed",
    "carry",
    "resume",
    "begin",
    "follow",
    "deliver",
    "launch",
    "kick",
    "ahead",
    "onward",
    "plan",
    "file",
    "prompt",
    "mission",
    "role",
    "duty",
    "wave",
    "campaign",
    "report",
    "go",
    // status
    "done",
    "complete",
    "ready",
    "fixed",
    "sorted",
    "resolved",
    "solved",
    "hit",
    "limit",
    "quota",
    "reset",
    "blocked",
    "unblocked",
    "stuck",
    "paused",
    "pause",
    "resumed",
    "restarted",
    "restart",
    "available",
    "busy",
    "free",
    "status",
    "update",
    "progress",
    // permission
    "cleared",
    "clear",
    "allowed",
    "allow",
    "approved",
    "approve",
    "permission",
    "permitted",
    "granted",
    "authorised",
    "authorized",
    "green",
    "light",
];

/// Words that open a question: a question about status is still a question.
const ASKING: &[&str] = &[
    "why", "what", "how", "when", "where", "which", "who", "whose", "whom", "did", "does", "do",
    "is", "are", "was", "were", "can", "could", "should", "would", "will", "has", "have",
];

/// Words that, read in order, tell an agent to go on with the work it has (today's list).
const GO_AHEAD: &[&[&str]] = &[
    &["carry", "on"],
    &["keep", "going"],
    &["keep", "at", "it"],
    &["go", "ahead"],
    &["go", "on"],
    &["press", "on"],
    &["move", "on"],
    &["back", "to", "it"],
    &["back", "to", "work"],
    &["as", "you", "were"],
    &["continue"],
    &["proceed"],
    &["resume"],
];
/// Longest statement read as a go-ahead (today's setting, in words).
const GO_AHEAD_WORDS: usize = 40;

/// True when a short statement tells the agent to go on with its current work: whatever status it
/// reports first ("we hit the usage limit, it's fine now, carry on"), it asks nothing new, and the
/// session already holds its work. A question, or a named file or path, is never a go-ahead.
pub fn is_go_ahead(text: &str) -> bool {
    let all = words(text);
    let asked = text.contains('?')
        || all
            .first()
            .is_some_and(|first| ASKING.contains(&first.as_str()));
    let names_path = text.split_whitespace().any(|t| {
        t.trim_start_matches(['"', '\'', '`', '('])
            .starts_with(['/', '~'])
    });
    !asked
        && !names_path
        && !all.is_empty()
        && all.len() <= GO_AHEAD_WORDS
        && GO_AHEAD.iter().any(|phrase| {
            all.windows(phrase.len()).any(|w| {
                w.iter()
                    .zip(phrase.iter())
                    .all(|(word, want)| word == want || stem(word) == stem(want))
            })
        })
}

/// Verbs that open a request to look something up (a closed class, today's list).
const LOOKUP_VERBS: &[&str] = &[
    "find",
    "recall",
    "remember",
    "check",
    "compare",
    "show",
    "list",
    "look",
    "remind",
    "search",
    "locate",
    "tell",
    "explain",
    "describe",
    "summarise",
    "summarize",
    "review",
    "trace",
];
/// Words that place what is asked in the past (a closed class, today's list).
const PAST_TIME: &[&str] = &[
    "yesterday",
    "earlier",
    "ago",
    "before",
    "previously",
    "previous",
    "last",
    "recently",
    "already",
    "once",
    "formerly",
    "originally",
];
/// Question words, wherever they open an indirect question (a closed class; "when" is left out,
/// since it mostly opens a time clause: "let me know when it is done").
const QUESTION_WORDS: &[&str] = &["what", "where", "which", "who", "whose", "why", "how"];
/// Verbs of wanting or seeking, by stem (a closed class).
const DESIRE: &[&str] = &["want", "need", "look", "search", "hunt", "seek", "after"];
/// Words that open a noun phrase (a closed class).
const DETERMINERS: &[&str] = &[
    "the", "a", "an", "our", "my", "his", "her", "their", "that", "those", "these", "this",
];
/// Verbs of being, having and modality: a sentence, not a bare phrase (a closed class).
const AUXILIARIES: &[&str] = &[
    "is", "are", "was", "were", "be", "been", "being", "am", "has", "have", "had", "do", "does",
    "did", "will", "would", "shall", "should", "can", "could", "may", "might", "must", "isn",
    "aren", "wasn", "doesn", "don", "won",
];
/// Who did something: the subject of a past-tense verb.
const PERSONS: &[&str] = &[
    "i", "we", "you", "he", "she", "they", "it", "someone", "who",
];
/// Irregular past-tense forms (a closed class); regular ones end in -ed.
const IRREGULAR_PAST: &[&str] = &[
    "done",
    "been",
    "gone",
    "written",
    "begun",
    "seen",
    "taken",
    "given",
    "chosen",
    "known",
    "spoken",
    "brought",
    "heard",
    "held",
    "said",
    "made",
    "wrote",
    "built",
    "ran",
    "found",
    "went",
    "got",
    "did",
    "had",
    "was",
    "were",
    "told",
    "thought",
    "chose",
    "set",
    "put",
    "left",
    "gave",
    "took",
    "spoke",
    "saw",
    "knew",
    "began",
    "came",
    "felt",
    "kept",
    "meant",
    "paid",
    "sent",
    "spent",
    "stood",
    "understood",
];

/// Words that point at the asking session's own work without naming it (closed classes, today's
/// lists): a pointing word followed, within one word, by a word for a unit of work.
const POINTING: &[&str] = &["this", "current", "present", "ongoing", "today's"];
const UNITS_OF_WORK: &[&str] = &[
    "campaign",
    "session",
    "conversation",
    "chat",
    "wave",
    "task",
    "run",
    "round",
    "directive",
];

/// True when a prompt points at the current session or campaign without naming it ("what did
/// this campaign settle?"): only that session's own episode can answer it.
pub fn points_at_current(text: &str) -> bool {
    let all = words(text);
    all.iter().enumerate().any(|(i, w)| {
        POINTING.contains(&w.as_str())
            && all[i + 1..].iter().take(2).any(|n| {
                UNITS_OF_WORK.contains(&n.as_str()) || UNITS_OF_WORK.contains(&stem(n).as_str())
            })
    })
}

/// A person followed by a past-tense verb, an auxiliary of the perfect between them allowed
/// ("we built", "we've built", "you had written").
fn person_did(all: &[String]) -> bool {
    let past_tense = |w: &str| {
        IRREGULAR_PAST.contains(&w) || (w.len() >= 5 && w.ends_with("ed") && !w.ends_with("eed"))
    };
    (0..all.len()).any(|i| {
        PERSONS.contains(&all[i].as_str()) && {
            let next = all.get(i + 1).map(String::as_str).unwrap_or_default();
            past_tense(next)
                || (matches!(next, "have" | "ve" | "had" | "d" | "has")
                    && all.get(i + 2).is_some_and(|w| past_tense(w)))
        }
    })
}

/// True when a prompt asks about past work by its form: a question, a request opening with a
/// verb of looking something up, or words that place it in the past (a past time, or a person
/// followed by a past-tense verb). An instruction or statement about present work is not.
pub fn asks_about_past(text: &str) -> bool {
    let all = words(text);
    let Some(first) = all.first() else {
        return false;
    };
    let opening = &all[..all.len().min(5)];
    text.contains('?')
        || ASKING.contains(&first.as_str())
        || LOOKUP_VERBS.contains(&first.as_str())
        || (first == "please"
            && all
                .get(1)
                .is_some_and(|w| LOOKUP_VERBS.contains(&w.as_str())))
        // An indirect question: a question word early on ("any idea where the brief went").
        || opening.iter().any(|w| QUESTION_WORDS.contains(&w.as_str()))
        // Something asked for to him ("show me", "give me", "pull up for me").
        || opening
            .iter()
            .enumerate()
            .any(|(i, w)| w == "me" && (i == 0 || opening[i - 1] != "let"))
        // He wants or needs something, or is looking for it (not to change something: "I need
        // to fix" is an instruction, "I need to find" is a look-up).
        || (0..all.len()).any(|i| {
            // A contraction's remnant may sit between ("i m looking").
            let at = if matches!(all.get(i + 1).map(String::as_str), Some("m" | "re" | "ve" | "d" | "ll")) {
                i + 2
            } else {
                i + 1
            };
            PERSONS.contains(&all[i].as_str())
                && all
                    .get(at)
                    .is_some_and(|w| DESIRE.contains(&stem(w).as_str()))
                && (all.get(at + 1).map(String::as_str) != Some("to")
                    || all.iter().any(|x| LOOKUP_VERBS.contains(&x.as_str())))
        })
        // A bare noun phrase, the way one types a search: a determiner first and no verb of
        // being, having or modality anywhere ("the qream rewrite brief").
        || (DETERMINERS.contains(&first.as_str())
            && !all.iter().any(|w| AUXILIARIES.contains(&w.as_str())))
        || all.iter().any(|w| PAST_TIME.contains(&w.as_str()))
        || person_did(&all)
}

/// True when a prompt's words place what it asks for in the past, not only ask: a past time
/// ("yesterday", "last week", "again"), a verb of the past ("did", "was", "happened"), a person
/// followed by a past-tense verb, or a request to recall or look something up. "Why is the bar
/// blank?" asks, but about the present.
pub fn points_to_past(text: &str) -> bool {
    let all = words(text);
    all.iter().any(|w| {
        PAST_TIME.contains(&w.as_str())
            || matches!(
                w.as_str(),
                "did" | "was" | "were" | "had" | "again" | "happened"
            )
    }) || all.first().is_some_and(|first| {
        LOOKUP_VERBS.contains(&first.as_str())
            || (first == "please"
                && all
                    .get(1)
                    .is_some_and(|w| LOOKUP_VERBS.contains(&w.as_str())))
    }) || person_did(&all)
}

/// Words that point back at work without naming any (a closed class, today's list): what a
/// continuation or stock hand-over says ("pick up where the last session left off").
const POINTING_BACK: &[&str] = &[
    "left",
    "off",
    "pick",
    "picked",
    "up",
    "back",
    "where",
    "session",
    "sessions",
    "conversation",
    "chat",
    "thread",
    "work",
    "working",
    "worked",
    "thing",
    "things",
    "stuff",
    "everything",
    "anything",
    "something",
    "next",
    "step",
    "steps",
    "read",
    "reread",
    "over",
    "last",
    "again",
    "continue",
    "continued",
    "continuing",
    "context",
    "notes",
    "note",
    "summary",
    "handoff",
    "state",
    "play",
    "where",
    "were",
    "stopped",
    "stop",
    "finish",
    "finished",
    "start",
    "started",
    "rest",
    "remaining",
    "previous",
    "portion",
    "above",
    "below",
    "covers",
    "ran",
    "out",
    "hours",
    "just",
];

/// True when a prompt names something beyond steering, pointing back and placing in time: one
/// subject word at least that is none of those. "Pick up where the last session left off" names
/// nothing; "where did the hook latency work stop" names the hook latency.
pub fn names_something(text: &str) -> bool {
    subject_words(text).iter().any(|(_, word)| {
        let stemmed = stem(word);
        !CONTROL.iter().any(|c| *c == word || stem(c) == stemmed)
            && !POINTING_BACK.contains(&word.as_str())
            && !PAST_TIME.contains(&word.as_str())
            && !IRREGULAR_PAST.contains(&word.as_str())
            && !ASKING.contains(&word.as_str())
            && !QUESTION_WORDS.contains(&word.as_str())
            && !PERSONS.contains(&word.as_str())
            && !AUXILIARIES.contains(&word.as_str())
            && !DETERMINERS.contains(&word.as_str())
    })
}

/// True when a prompt is a statement whose every subject word only steers the work (see
/// `CONTROL`): a hand-over, a status note or a permission, never a question.
pub fn is_control_talk(text: &str) -> bool {
    let asked = text.contains('?')
        || words(text)
            .first()
            .is_some_and(|first| ASKING.contains(&first.as_str()));
    let subject = subject_words(text);
    !asked
        && !subject.is_empty()
        && subject.iter().all(|(_, word)| {
            let stemmed = stem(word);
            CONTROL.iter().any(|c| *c == word || stem(c) == stemmed)
        })
}

/// The subject words of a text, in order, with their positions in the word stream.
pub fn subject_words(text: &str) -> Vec<(usize, String)> {
    words(text)
        .into_iter()
        .enumerate()
        .filter(|(_, w)| !is_filler(w))
        .collect()
}

/// A light English stemmer: inflections and a few derivations fold together
/// ("linking" ~ "link", "calibration" ~ "calibrated", "settings" ~ "setting" ~ "set").
pub fn stem(word: &str) -> String {
    let w = word.to_lowercase();
    let n = w.chars().count();
    if n <= 3 || !w.is_ascii() {
        return w;
    }
    const RULES: &[(&str, &str)] = &[
        ("nesses", ""),
        ("ness", ""),
        ("ations", "at"),
        ("ation", "at"),
        ("ments", ""),
        ("ment", ""),
        ("ingly", ""),
        ("edly", ""),
        ("ings", ""),
        ("ing", ""),
        ("ies", "y"),
        ("ied", "y"),
        ("ers", ""),
        ("er", ""),
        ("ed", ""),
        ("ly", ""),
        ("es", ""),
        ("s", ""),
    ];
    let mut s = w.clone();
    for (suffix, with) in RULES {
        if let Some(rest) = w.strip_suffix(suffix) {
            if rest.len() + with.len() < 3 {
                continue;
            }
            // "es" ends a plural only after a sibilant; elsewhere the "e" belongs to the word.
            if *suffix == "es"
                && !(rest.ends_with(['s', 'x', 'z'])
                    || rest.ends_with("ch")
                    || rest.ends_with("sh"))
            {
                continue;
            }
            if *suffix == "s" && (rest.ends_with('s') || rest.ends_with('u') || rest.ends_with('i'))
            {
                continue;
            }
            // "apply" is not "app" + "ly".
            if *suffix == "ly" && rest.len() < 4 {
                continue;
            }
            s = format!("{rest}{with}");
            break;
        }
    }
    if s.len() > 3 && s.ends_with('e') {
        s.pop();
    }
    s
}

/// Spelling fold: "y" inside a word reads as "i", "ph" as "f", doubled letters as one
/// ("sym" ~ "sim", "running" ~ "runing").
pub fn fold(word: &str) -> String {
    let replaced = word.replace("ph", "f");
    let mut out = String::with_capacity(replaced.len());
    for (i, c) in replaced.chars().enumerate() {
        let c = if i > 0 && c == 'y' { 'i' } else { c };
        if out.ends_with(c) && c.is_alphabetic() {
            continue;
        }
        out.push(c);
    }
    out
}

/// The matching key of a word: its stem, folded.
pub fn key(word: &str) -> String {
    fold(&stem(word))
}

/// Spelling variants of a stem to look up in a vocabulary: itself and each "i"/"y" swap.
fn spellings_of(stem: &str) -> Vec<String> {
    let mut out = vec![stem.to_owned()];
    let chars: Vec<char> = stem.chars().collect();
    for (i, c) in chars.iter().enumerate().skip(1) {
        let swap = match c {
            'i' => 'y',
            'y' => 'i',
            _ => continue,
        };
        let mut v = chars.clone();
        v[i] = swap;
        out.push(v.into_iter().collect());
    }
    out.truncate(4);
    out
}

/// His names for his projects and tools, one word each (lowercased): when a prompt names one, a
/// passage that does not is not about it. Read once from the names list the voice filing keeps
/// (`LORENGINE_NAMES` overrides the file); without it there are no such anchors.
pub fn names() -> &'static BTreeSet<String> {
    static NAMES: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let path = std::env::var_os("LORENGINE_NAMES")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| {
                    std::path::PathBuf::from(h)
                        .join("01_governance/skills/voice-note-ledger/names.json")
                })
            });
        let Some(text) = path
            .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() < (4 << 20)))
            .and_then(|p| std::fs::read_to_string(p).ok())
        else {
            return BTreeSet::new();
        };
        let Ok(serde_json::Value::Array(entries)) = serde_json::from_str(&text) else {
            return BTreeSet::new();
        };
        let mut out = BTreeSet::new();
        for entry in entries {
            let canonical = entry.get("canonical").and_then(|v| v.as_str());
            let variants = entry
                .get("variants")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str());
            for name in canonical.into_iter().chain(variants) {
                let lower = name.to_lowercase();
                if lower.chars().all(char::is_alphanumeric) && !is_filler(&lower) {
                    out.insert(lower);
                }
            }
        }
        out
    })
}

/// A store's word statistics: how many documents it holds and which words it knows.
pub trait Vocabulary {
    /// Documents in the store, when known.
    fn documents(&self) -> Option<u64>;
    /// Words of the store starting with `prefix` and their document counts, at most `limit`.
    /// `None` when the store keeps no word list.
    fn starting_with(&self, prefix: &str, limit: usize) -> Option<Vec<(String, u64)>>;
}

/// One thing the prompt names: every spelling of it the store knows, and how specific it is.
#[derive(Clone, Debug)]
pub struct Concept {
    /// The prompt's own words for it.
    pub label: String,
    /// Matching keys (a joined pair's key, or the word's key).
    pub keys: BTreeSet<String>,
    /// Full-text clauses, each already quoted (a word, a prefix or a phrase).
    pub clauses: Vec<String>,
    /// Inverse document frequency in this store (1.0 when the store cannot say), at most the ceiling.
    pub weight: f32,
    /// One of his names for a project or tool.
    pub anchor: bool,
}

/// What a prompt is about, weighed against one store.
#[derive(Clone, Debug, Default)]
pub struct Subject {
    pub concepts: Vec<Concept>,
    /// The store could weigh words (large enough, with a word list).
    pub weighed: bool,
}

/// How much of a subject one passage covers.
#[derive(Clone, Debug, Default)]
pub struct Coverage {
    pub matched: usize,
    /// The prompt's distinctive concepts (see `Subject::distinctive`) and how many are here.
    pub distinct_matched: usize,
    pub distinct_total: usize,
    /// One of the prompt's names of his is in the passage.
    pub anchored: bool,
    pub weight: f32,
    pub share: f32,
}

fn idf(documents: u64, df: u64) -> f32 {
    let (n, df) = (documents as f32, df as f32);
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

/// Words of the vocabulary under `prefix` whose key is `wanted`.
fn known(vocab: &dyn Vocabulary, prefix: &str, wanted: &str) -> Option<Vec<(String, u64)>> {
    if prefix.chars().count() < 3 {
        return vocab.starting_with(prefix, 1).map(|v| {
            v.into_iter()
                .filter(|(t, _)| t == prefix && key(t) == wanted)
                .collect()
        });
    }
    vocab.starting_with(prefix, 200).map(|v| {
        v.into_iter()
            .filter(|(t, _)| key(t) == wanted)
            .take(12)
            .collect()
    })
}

fn quoted(term: &str) -> String {
    format!("\"{term}\"")
}

impl Subject {
    /// Weigh the subject words of `text` against a store's vocabulary.
    pub fn of(text: &str, vocab: Option<&dyn Vocabulary>) -> Self {
        // A long question (a named file's opening) is weighed by its first distinct words only:
        // at most MAX_CONCEPTS survive, and each word weighed costs store lookups.
        let mut distinct = BTreeSet::new();
        let found: Vec<(usize, String)> = subject_words(text)
            .into_iter()
            .filter(|(_, word)| {
                let k = key(word);
                distinct.contains(&k) || (distinct.len() < WEIGHED_WORDS && distinct.insert(k))
            })
            .collect();
        let documents = vocab.and_then(Vocabulary::documents).unwrap_or(0);
        let has_list = vocab.is_some_and(|v| v.starting_with("a", 1).is_some());
        let weighed = has_list && documents >= MIN_STATS_DOCS;
        let mut concepts: Vec<Concept> = Vec::new();
        let mut consumed = BTreeSet::new();
        let mut seen_keys = BTreeSet::new();
        // Adjacent words the store knows as one word are one subject ("sim linking" ~ "symlink",
        // "set up" ~ "setup"); the second may be a particle, the first is a subject word.
        if let (Some(vocab), true) = (vocab, has_list) {
            let all = words(text);
            let mut looked = 0usize;
            for i in 0..all.len().saturating_sub(1) {
                let (a, b) = (&all[i], &all[i + 1]);
                // A function word joins only as a verb's particle ("set up" ~ "setup").
                if consumed.contains(&i)
                    || is_filler(a)
                    || is_tone(b)
                    || (is_filler(b) && !PARTICLES.contains(&b.as_str()))
                    || b.chars().count() < 2
                    || b.chars().all(|c| c.is_ascii_digit())
                {
                    continue;
                }
                looked += 1;
                if looked > PAIR_LOOKUPS {
                    break;
                }
                let joined = format!("{a}{b}");
                let wanted = key(&joined);
                let mut terms = Vec::new();
                for prefix in spellings_of(&stem(&joined)) {
                    terms.extend(known(vocab, &prefix, &wanted).unwrap_or_default());
                }
                terms.sort();
                terms.dedup();
                if terms.is_empty() {
                    continue;
                }
                let df = terms.iter().map(|(_, d)| *d).max().unwrap_or(0);
                // A joined spelling almost no passage uses is an accident of the text, not a word.
                if df < JOINED_MIN_DOCS {
                    continue;
                }
                let mut clauses: Vec<String> = terms.iter().map(|(t, _)| quoted(t)).collect();
                clauses.push(format!("\"{a} {b}\""));
                clauses.truncate(16);
                consumed.insert(i);
                consumed.insert(i + 1);
                seen_keys.insert(wanted.clone());
                concepts.push(Concept {
                    label: format!("{a} {b}"),
                    keys: BTreeSet::from([wanted]),
                    clauses,
                    weight: if weighed {
                        idf(documents, df).min(CONCEPT_CEILING)
                    } else {
                        1.0
                    },
                    anchor: false,
                });
            }
        }
        for (i, word) in &found {
            if consumed.contains(i) {
                continue;
            }
            let wanted = key(word);
            if !seen_keys.insert(wanted.clone()) {
                continue;
            }
            let Some(vocab) = vocab.filter(|_| has_list) else {
                // No word list: the word itself and its stem as a prefix, weighed flat.
                let mut clauses = vec![quoted(word)];
                let s = stem(word);
                if s != *word && s.chars().count() >= 4 && s.chars().all(char::is_alphanumeric) {
                    clauses.push(format!("{}*", quoted(&s)));
                }
                concepts.push(Concept {
                    label: word.clone(),
                    keys: BTreeSet::from([wanted]),
                    clauses,
                    weight: 1.0,
                    anchor: names().contains(word),
                });
                continue;
            };
            let s = stem(word);
            let mut terms: Vec<(String, u64)> = Vec::new();
            for prefix in spellings_of(&s) {
                terms.extend(known(vocab, &prefix, &wanted).unwrap_or_default());
            }
            if s != *word {
                terms.extend(known(vocab, word, &wanted).unwrap_or_default());
            }
            terms.sort();
            terms.dedup();
            let mut clauses: Vec<String> = terms.iter().map(|(t, _)| quoted(t)).collect();
            let mut df = terms.iter().map(|(_, d)| *d).max().unwrap_or(0);
            // A word the store knows split in two ("symlink" ~ "sim linking").
            let mut phrases = Vec::new();
            let chars: Vec<char> = s.chars().collect();
            if chars.len() >= 6 && s.is_ascii() {
                for cut in 3..=chars.len() - 3 {
                    let (head, tail): (String, String) =
                        (chars[..cut].iter().collect(), chars[cut..].iter().collect());
                    let tail_key = key(&tail);
                    let tails = known(vocab, &tail, &tail_key).unwrap_or_default();
                    if tails.is_empty() {
                        continue;
                    }
                    for head in spellings_of(&head) {
                        let heads = vocab.starting_with(&head, 1).unwrap_or_default();
                        let Some((_, head_df)) = heads.into_iter().find(|(t, _)| *t == head) else {
                            continue;
                        };
                        for (tail, tail_df) in tails.iter().take(8) {
                            phrases.push(format!("\"{head} {tail}\""));
                            df = df.max(head_df.min(*tail_df).min(64));
                        }
                    }
                }
            }
            clauses.truncate(12);
            phrases.truncate(8);
            clauses.extend(phrases);
            if clauses.is_empty() {
                // The store has never seen the word: it cannot match anything here.
                continue;
            }
            let anchor = names().contains(word);
            concepts.push(Concept {
                label: word.clone(),
                keys: BTreeSet::from([wanted]),
                clauses,
                // A name of his is the subject itself, however often his records use it.
                weight: if !weighed {
                    1.0
                } else if anchor {
                    CONCEPT_CEILING
                } else {
                    idf(documents, df.max(1)).min(CONCEPT_CEILING)
                },
                anchor,
            });
        }
        concepts.sort_by(|a, b| b.weight.total_cmp(&a.weight).then(a.label.cmp(&b.label)));
        concepts.truncate(MAX_CONCEPTS);
        Self { concepts, weighed }
    }

    /// True when nothing of the prompt is specific enough to search on in this store.
    pub fn is_empty(&self) -> bool {
        self.concepts.is_empty()
            || (self.weighed
                && self
                    .concepts
                    .iter()
                    .all(|c| c.weight < setting("SUBJECT_FLOOR", SUBJECT_FLOOR)))
            || (self.weighed
                && self.concepts.len() == 1
                && self.concepts[0].weight < setting("SINGLE_FLOOR", SINGLE_FLOOR))
    }

    fn group(concept: &Concept) -> String {
        format!("({})", concept.clauses.join(" OR "))
    }

    /// Full-text query requiring the `top` most specific concepts together.
    pub fn all_of(&self, top: usize) -> Option<String> {
        let chosen: Vec<String> = self.concepts.iter().take(top).map(Self::group).collect();
        (chosen.len() >= 2).then(|| chosen.join(" AND "))
    }

    /// Full-text query for any of the concepts.
    pub fn any_of(&self) -> Option<String> {
        let chosen: Vec<String> = self.concepts.iter().map(Self::group).collect();
        (!chosen.is_empty()).then(|| chosen.join(" OR "))
    }

    /// Full-text query for the spellings the prompt did not use (other forms, joined or split
    /// words, spelling folds), each concept's variants together with the rest of the subject when
    /// there is more of it; `None` when there are none.
    pub fn variants_of(&self, typed: &str) -> Option<String> {
        // Another spelling, not merely another form: a joined or split word, or a different stem.
        let own: BTreeSet<String> = words(typed).iter().map(|w| stem(w)).collect();
        let mut groups = Vec::new();
        for (n, concept) in self.concepts.iter().enumerate() {
            let joined = stem(&concept.label.replace(' ', ""));
            let other: Vec<&str> = concept
                .clauses
                .iter()
                .filter(|c| {
                    let term = c.trim_matches('"');
                    term.contains(' ')
                        || (!own.contains(&stem(term)) && stem(term) != joined)
                        || (concept.label.contains(' ') && !term.contains(' '))
                })
                .map(String::as_str)
                .collect();
            if other.is_empty() {
                continue;
            }
            let variants = format!("({})", other.join(" OR "));
            let rest: Vec<String> = self
                .concepts
                .iter()
                .enumerate()
                .filter(|(m, _)| *m != n)
                .take(3)
                .map(|(_, c)| Self::group(c))
                .collect();
            groups.push(if rest.is_empty() {
                variants
            } else {
                format!("({variants} AND ({}))", rest.join(" OR "))
            });
        }
        (!groups.is_empty()).then(|| groups.join(" OR "))
    }

    /// The subject's words, for a meaning search free of tone.
    pub fn text(&self) -> String {
        self.concepts
            .iter()
            .map(|c| c.label.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn keys_of(text: &str) -> BTreeSet<String> {
        let w = words(text);
        let mut keys = BTreeSet::new();
        for (i, word) in w.iter().enumerate() {
            if is_filler(word) {
                continue;
            }
            keys.insert(key(word));
            if let Some(next) = w.get(i + 1) {
                keys.insert(key(&format!("{word}{next}")));
            }
        }
        keys
    }

    /// How much of the subject a passage covers; tone and filler in the passage never count.
    pub fn coverage(&self, text: &str) -> Coverage {
        let keys = Self::keys_of(text);
        let total: f32 = self.concepts.iter().map(|c| c.weight).sum();
        let mut out = Coverage::default();
        let floor = self.distinctive();
        for c in &self.concepts {
            let distinct = c.weight >= floor;
            out.distinct_total += usize::from(distinct);
            if c.keys.iter().any(|k| keys.contains(k)) {
                out.matched += 1;
                out.distinct_matched += usize::from(distinct);
                out.weight += c.weight;
                out.anchored |= c.anchor;
            }
        }
        out.share = if total > 0.0 { out.weight / total } else { 0.0 };
        out
    }

    /// The weight of the most specific concept a passage holds (0 when it holds none). In a store
    /// too small to weigh words every concept weighs alike, so any match counts as specific.
    pub fn heaviest(&self, text: &str) -> f32 {
        let keys = Self::keys_of(text);
        self.concepts
            .iter()
            .filter(|c| c.keys.iter().any(|k| keys.contains(k)))
            .map(|c| if self.weighed { c.weight } else { f32::MAX })
            .fold(0.0, f32::max)
    }

    /// The weight from which a concept is one of the prompt's distinctive terms: near the rarest
    /// (three quarters of its weight) and rare in itself (today's settings). In a store too small
    /// to weigh words, every concept is distinctive.
    pub fn distinctive(&self) -> f32 {
        let most = self.concepts.iter().map(|c| c.weight).fold(0.0, f32::max);
        let least = self
            .concepts
            .iter()
            .map(|c| c.weight)
            .fold(f32::MAX, f32::min);
        if most <= least {
            return least;
        }
        (setting("DISTINCT_SHARE", 0.75) * most).max(setting("DISTINCT_MIN", 3.0))
    }

    /// The absolute agreement test: a passage holds the prompt's distinctive terms (one of one or
    /// two, two of more), not merely its common ones.
    pub fn agrees(&self, coverage: &Coverage) -> bool {
        if setting("AGREE", 1.0) == 0.0 {
            return true;
        }
        let needed = if coverage.distinct_total <= 2 { 1 } else { 2 };
        coverage.distinct_total > 0 && coverage.distinct_matched >= needed
    }

    /// True when a passage is about the subject: a name of his the prompt uses must be there; a
    /// one-concept subject must be matched; otherwise at least two concepts and the share floor.
    pub fn about(&self, coverage: &Coverage) -> bool {
        let anchors = setting("ANCHORS", 1.0) > 0.0;
        if self.is_empty()
            || (anchors && self.concepts.iter().any(|c| c.anchor) && !coverage.anchored)
        {
            return false;
        }
        if self.concepts.len() == 1 {
            return coverage.matched == 1;
        }
        coverage.matched >= setting("MIN_MATCHED", 2.0) as usize
            && coverage.share >= setting("SHARE_FLOOR", SHARE_FLOOR)
    }

    /// The part of a passage that matters: the window of about `chars` characters holding the
    /// most subject words, opening at a line start when one is near.
    pub fn passage(&self, text: &str, chars: usize) -> String {
        let all: Vec<char> = text.chars().collect();
        if all.len() <= chars {
            return text.to_owned();
        }
        let wanted: BTreeSet<&String> = self.concepts.iter().flat_map(|c| c.keys.iter()).collect();
        // Spans of words (char offsets) and whether each is a subject word.
        let mut spans: Vec<(usize, usize, String)> = Vec::new();
        let mut start = None;
        for (i, c) in all.iter().enumerate() {
            match (c.is_alphanumeric(), start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    spans.push((s, i, all[s..i].iter().collect::<String>().to_lowercase()));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            spans.push((
                s,
                all.len(),
                all[s..].iter().collect::<String>().to_lowercase(),
            ));
        }
        let mut hits = Vec::new();
        for (n, (s, _, w)) in spans.iter().enumerate() {
            if is_filler(w) {
                continue;
            }
            let single = wanted.contains(&key(w));
            let paired = spans
                .get(n + 1)
                .is_some_and(|(_, _, next)| wanted.contains(&key(&format!("{w}{next}"))));
            if single || paired {
                hits.push(*s);
            }
        }
        let lead = 160.min(chars / 4);
        let mut best = (0usize, 0usize);
        for &h in &hits {
            let from = h.saturating_sub(lead);
            let count = hits
                .iter()
                .filter(|&&x| x >= from && x < from + chars)
                .count();
            if count > best.1 {
                best = (from, count);
            }
        }
        let mut from = best.0;
        // Open at the line start or a word start just before the window.
        if from > 0 {
            if let Some(nl) = all[from.saturating_sub(lead)..from]
                .iter()
                .rposition(|c| *c == '\n')
            {
                from = from.saturating_sub(lead) + nl + 1;
            } else {
                while from > 0 && all[from - 1].is_alphanumeric() {
                    from -= 1;
                }
            }
        }
        let mut to = (from + chars).min(all.len());
        if to < all.len() {
            if let Some(space) = all[from..to].iter().rposition(|c| c.is_whitespace()) {
                if space > chars / 2 {
                    to = from + space;
                }
            }
        }
        let mut out = String::new();
        if from > 0 {
            out.push('…');
        }
        out.extend(all[from..to].iter());
        if to < all.len() {
            out.push('…');
        }
        out
    }
}

/// Words just before a subject word that make it an action ("to build", "we build", "can build",
/// "and build") rather than the thing named ("a build folder", "per-task builds") (today's list).
const ACTION_BEFORE: &[&str] = &[
    "to", "i", "we", "you", "they", "he", "she", "it", "m", "re", "ll", "d", "be", "been", "being",
    "am", "is", "are", "was", "were", "can", "could", "will", "would", "should", "shall", "might",
    "must", "may", "let", "lets", "and", "or", "then", "also", "just", "not", "don", "didn",
    "doesn", "cannot", "cant", "dont", "won", "start", "starting", "started", "help", "go",
    "please", "who", "that", "which",
];

/// Words just after an action word that open its object ("build a library", "build it out"): the
/// word is then the everyday verb of making something, not the subject itself (today's list).
const OBJECT_OPENERS: &[&str] = &[
    "a",
    "an",
    "the",
    "this",
    "that",
    "these",
    "those",
    "it",
    "them",
    "him",
    "her",
    "us",
    "me",
    "out",
    "up",
    "my",
    "our",
    "your",
    "his",
    "their",
    "its",
    "some",
    "all",
    "every",
    "each",
    "something",
    "anything",
    "everything",
    "stuff",
    "things",
    "what",
    "whatever",
];

/// Most places counted per concept in one passage (today's setting): repetition is not more relevance.
pub const USES_CAP: usize = 3;

/// How one passage uses a question's subject.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Relevance {
    /// Share of the subject's weight the passage covers (0 to 1).
    pub share: f32,
    /// Concepts matched.
    pub matched: usize,
    /// One of his names the question uses is in the passage.
    pub anchored: bool,
    /// Places the subject is used the way the question uses it (a thing named, or an action),
    /// at most `USES_CAP` per concept.
    pub uses: usize,
}

/// A text's words with whether each opens a sentence or a line.
fn words_with_openings(text: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut opening = true;
    let mut next_opening = true;
    for c in text.chars() {
        if c.is_alphanumeric() {
            if current.is_empty() {
                opening = next_opening;
                next_opening = false;
            }
            current.extend(c.to_lowercase());
            continue;
        }
        if !current.is_empty() {
            out.push((std::mem::take(&mut current), opening));
        }
        if matches!(c, '.' | '!' | '?' | '\n') {
            next_opening = true;
        }
    }
    if !current.is_empty() {
        out.push((current, opening));
    }
    out
}

/// True where the word at `at` is the subject a question names as a thing: the thing itself ("a
/// build folder", "per-task builds"), or the bare action on it with no object ("only have to
/// build once"); not the everyday verb of making something ("to build a bigger project"), not an
/// instruction opening a sentence, and not an "-ing" form unless the question's own word is one.
fn names_thing(words: &[(String, bool)], at: usize, typed_ing: bool) -> bool {
    let (word, opening) = &words[at];
    if word.strip_suffix('s').unwrap_or(word).ends_with("ing") && !typed_ing {
        return false;
    }
    // An instruction opens with the bare word ("Build the scenes"), never with a plural ("Builds
    // share one folder").
    if *opening && !word.ends_with('s') {
        return false;
    }
    let after_action = at
        .checked_sub(1)
        .is_some_and(|b| ACTION_BEFORE.contains(&words[b].0.as_str()));
    !after_action
        || !words
            .get(at + 1)
            .is_some_and(|(next, _)| OBJECT_OPENERS.contains(&next.as_str()))
}

impl Subject {
    /// For each concept, whether the question names it as a thing (rather than an action).
    pub fn named_as_things(&self, question: &str) -> Vec<bool> {
        let words = words_with_openings(question);
        self.concepts
            .iter()
            .map(|c| {
                if c.label.contains(' ') {
                    return true;
                }
                let typed_ing = c.label.trim_end_matches('s').ends_with("ing");
                match words.iter().position(|(w, _)| *w == c.label) {
                    // The question's own first word is not an instruction to read as an action.
                    Some(at) => {
                        let mut words = words.clone();
                        words[at].1 = false;
                        names_thing(&words, at, typed_ing)
                    }
                    None => true,
                }
            })
            .collect()
    }

    /// How relevant a passage is to the subject: the share of its weight covered, and how often the
    /// subject is used the way the question uses it (`as_things` from `named_as_things`). A word
    /// the question names as a thing counts where the passage names it too ("a build folder"), not
    /// where it is an everyday action ("I'm building the right thing").
    pub fn relevance(&self, as_things: &[bool], text: &str) -> Relevance {
        let coverage = self.coverage(text);
        let words = words_with_openings(text);
        let mut uses = 0usize;
        for (n, concept) in self.concepts.iter().enumerate() {
            let as_thing = as_things.get(n).copied().unwrap_or(true);
            let joined = concept.label.contains(' ');
            let typed_ing = concept.label.trim_end_matches('s').ends_with("ing");
            let mut count = 0usize;
            for at in 0..words.len() {
                let (word, _) = &words[at];
                let single = concept.keys.contains(&key(word));
                let paired = joined
                    && words.get(at + 1).is_some_and(|(next, _)| {
                        concept.keys.contains(&key(&format!("{word}{next}")))
                    });
                if !(single || paired) || is_filler(word) {
                    continue;
                }
                if joined || !as_thing || names_thing(&words, at, typed_ing) {
                    count += 1;
                }
            }
            uses += count.min(USES_CAP);
        }
        Relevance {
            share: coverage.share,
            matched: coverage.matched,
            anchored: coverage.anchored,
            uses,
        }
    }

    /// True when a passage of this relevance belongs to the subject: a name of his the question
    /// uses must be there; one concept must be matched; more need the share floor.
    pub fn relevant(&self, relevance: &Relevance) -> bool {
        if self.concepts.is_empty() {
            return true;
        }
        if self.concepts.iter().any(|c| c.anchor) && !relevance.anchored {
            return false;
        }
        if self.concepts.len() == 1 {
            return relevance.matched == 1;
        }
        relevance.share >= setting("SHARE_FLOOR", SHARE_FLOOR)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_question_is_weighed_by_its_first_distinct_words() {
        let names = [
            "amber", "basalt", "cobalt", "dahlia", "ember", "fjord", "garnet", "harbor", "indigo",
            "jasper", "kestrel", "lagoon", "marble", "nectar", "onyx", "pebble", "quartz", "raven",
            "saffron", "tundra", "umber", "velvet", "willow", "xenon", "yarrow", "zephyr", "acorn",
            "birch", "cedar", "delta", "elm", "fern", "grove", "heath", "iris", "juniper", "kelp",
            "larch", "maple", "nettle", "oak", "poplar", "quince", "rowan", "sorrel", "thistle",
        ];
        let text = names.join(" ");
        let subject = Subject::of(&text, None);
        let late: BTreeSet<&str> = names[WEIGHED_WORDS..].iter().copied().collect();
        assert!(!subject.concepts.is_empty());
        assert!(
            subject
                .concepts
                .iter()
                .all(|c| !late.contains(c.label.as_str())),
            "a word past the first {WEIGHED_WORDS} distinct words was weighed"
        );
    }

    #[test]
    fn a_passage_agrees_only_when_it_holds_the_distinctive_terms() {
        let mut subject = Subject::of("lantern relay plan review", None);
        for c in subject.concepts.iter_mut() {
            c.weight = match c.label.as_str() {
                "lantern" => 6.5,
                "relay" => 6.0,
                "plan" => 2.0,
                _ => 2.5,
            };
        }
        let agrees = |text: &str| subject.agrees(&subject.coverage(text));
        assert!(agrees("the lantern relay ships friday"));
        assert!(!agrees("the plan for the review"), "common terms only");
        assert!(
            agrees("the lantern plan review"),
            "one of two distinctive terms"
        );
        // A store too small to weigh words: every concept is distinctive.
        let flat = Subject::of("lantern relay", None);
        assert!(flat.agrees(&flat.coverage("lantern relay")));
        assert!(flat.agrees(&flat.coverage("relay only")));
        let three = Subject::of("lantern relay harbour", None);
        assert!(
            !three.agrees(&three.coverage("relay only")),
            "two of three or more"
        );
    }

    #[test]
    fn pointing_at_the_current_work_is_recognised() {
        for prompt in [
            "what did this campaign settle about the relay",
            "summarise the current session so far",
            "which files did this wave change?",
        ] {
            assert!(points_at_current(prompt), "{prompt}");
        }
        for prompt in [
            "what did the lorengine memory back campaign settle",
            "this relay plan, where is it",
            "the session reference format",
        ] {
            assert!(!points_at_current(prompt), "{prompt}");
        }
    }

    #[test]
    fn questions_and_words_about_the_past_ask_for_retrieval() {
        for prompt in [
            "what did we decide about the checkpoint labels",
            "where is the brief for the qream rewrite?",
            "find the relay plan",
            "please check the gate review notes",
            "the relay plan we agreed last week",
            "I said something about the harbour lights",
            "remind me of the kev evaluation",
            "show me the relay plan",
            "I need the brief for the qream rewrite",
            "I'm looking for the decision on checkpoint labels",
            "any idea where the harbour notes went",
            "the qream rewrite brief",
            "give me the outcome of the zerde record design",
        ] {
            assert!(asks_about_past(prompt), "{prompt}");
        }
        for prompt in [
            "fix the relation builder so it reads codex rollouts",
            "add a test for the shadow filter",
            "the build is broken again",
            "run the full suite now",
            "I need to fix the relay plan",
            "let me know when the build is done",
            "",
        ] {
            assert!(!asks_about_past(prompt), "{prompt}");
        }
    }

    #[test]
    fn go_aheads_are_silent_whatever_status_they_report() {
        for prompt in [
            "we hit a limit, now fine, carry on",
            "We hit the usage limit. It's fine now, carry on.",
            "You hit your usage limit earlier; it has reset, please carry on with the work.",
            "Sorry, we ran into the rate limit, it's back now. Carry on.",
            "The Codex usage limit was reached, all good now, keep going with your task.",
            "limit hit earlier, resolved now — continue where you left off",
            "they're done, you're cleared, keep going",
            "Network dropped for a minute; proceed.",
        ] {
            assert!(is_go_ahead(prompt), "{prompt}");
        }
        for prompt in [
            "why did we hit the usage limit, then carry on",
            "continue with /example/operator/04_zavent/lorengine/src/lib.rs",
            "how do I continue a Codex session",
            "the lantern relay plan for the gate review",
            "",
        ] {
            assert!(!is_go_ahead(prompt), "{prompt}");
        }
    }

    #[test]
    fn control_talk_is_recognised_and_subjects_and_questions_are_not() {
        for prompt in [
            "Execute your directive now.",
            "  Execute your directive now.\n",
            "we hit a limit, now fine, carry on",
            "they're done, you're cleared, keep going",
            "Codex quota reset, you are unblocked, resume.",
            "Read your brief and carry on.",
            "Proceed with the next task, then report.",
            "Go ahead with wave 3 of the campaign.",
            "Follow the hand-over file and deliver.",
        ] {
            assert!(is_control_talk(prompt), "{prompt}");
        }
        for prompt in [
            "where is the L02 directive",
            "what did the campaign report say about latency",
            "execute the lantern relay plan",
            "why did we hit the limit",
            "is the quota reset yet?",
            "continue",
            "",
        ] {
            assert!(!is_control_talk(prompt), "{prompt}");
        }
    }

    use super::*;

    #[test]
    fn relevance_counts_the_subject_used_as_the_question_uses_it() {
        let subject = Subject::of("builds", None);
        let question = "what has he said about builds this week";
        let as_things = subject.named_as_things(question);
        assert_eq!(as_things, vec![true]);
        let named = subject.relevance(
            &as_things,
            "he talked about sim linking a build folder so that his swarm would only have to build once",
        );
        let made = subject.relevance(&as_things, "if you want to build a bigger project");
        let verbs = subject.relevance(
            &as_things,
            "I doubt what I'm building is the right thing to be building. Build it for yourself, we build them.",
        );
        assert_eq!((named.share, named.uses), (1.0, 2));
        assert_eq!((made.share, made.uses), (1.0, 0));
        assert_eq!((verbs.share, verbs.uses), (1.0, 0));
        let plural = subject.relevance(&as_things, "Builds share one folder per project.");
        assert_eq!(plural.uses, 1);
        // Asked as an action, every use counts.
        let action = Subject::of("build", None);
        let as_actions = action.named_as_things("how do we build the index");
        assert_eq!(as_actions, vec![false]);
        assert_eq!(
            action
                .relevance(&as_actions, "we build it, then build again")
                .uses,
            2
        );
        assert!(subject.relevant(&named) && subject.relevant(&verbs));
        assert!(!subject.relevant(&subject.relevance(&as_things, "nothing of the kind")));
    }

    struct Fixed(Vec<(&'static str, u64)>, u64);
    impl Vocabulary for Fixed {
        fn documents(&self) -> Option<u64> {
            Some(self.1)
        }
        fn starting_with(&self, prefix: &str, limit: usize) -> Option<Vec<(String, u64)>> {
            let mut v: Vec<(String, u64)> = self
                .0
                .iter()
                .filter(|(t, _)| t.starts_with(prefix))
                .map(|(t, d)| (t.to_string(), *d))
                .collect();
            v.sort();
            v.truncate(limit);
            Some(v)
        }
    }

    fn store() -> Fixed {
        Fixed(
            vec![
                ("symlink", 400),
                ("symlinks", 90),
                ("sim", 24),
                ("linking", 138),
                ("link", 1100),
                ("build", 5000),
                ("builds", 900),
                ("folder", 3000),
                ("folders", 900),
                ("setup", 2000),
                ("set", 6000),
                ("errors", 3000),
                ("disk", 1500),
                ("taleb", 12),
                ("tails", 40),
                ("fat", 60),
                ("a", 50000),
            ],
            55_000,
        )
    }

    #[test]
    fn tone_and_filler_are_never_subject() {
        for prompt in [
            "continue",
            "stop everything you're doing right now you retarded fuck",
            "this is still taking unreasonably long",
            "Tell me what the fuck, now!",
        ] {
            assert!(subject_words(prompt).is_empty(), "{prompt}");
        }
        let s = Subject::of("looks like there were errors. continue", Some(&store()));
        assert!(s.is_empty(), "a common word alone is no subject");
    }

    #[test]
    fn spacing_and_joining_variants_are_one_subject() {
        assert_eq!(key("symlink"), key("simlinking"));
        assert_eq!(key("setup"), key("set") + &key("up"));
        let vocab = store();
        let spoken = Subject::of("sim linking a build folder", Some(&vocab));
        assert!(spoken
            .concepts
            .iter()
            .any(|c| c.label == "sim linking" && c.clauses.contains(&"\"symlink\"".to_owned())));
        let typed = Subject::of("symlink build folder", Some(&vocab));
        assert!(typed
            .concepts
            .iter()
            .any(|c| c.clauses.iter().any(|q| q.starts_with("\"sim link"))));
        let note = "he talked about sim linking a build folder so that his swarm would build once";
        assert!(typed.about(&typed.coverage(note)));
        assert!(spoken
            .about(&spoken.coverage("Symlink the build folder: one target for all worktrees")));
    }

    #[test]
    fn incidental_words_do_not_match() {
        let vocab = store();
        let s = Subject::of(
            "why suddenly my previously fat healthy disk is down to almost a fucking hundred gb",
            Some(&vocab),
        );
        assert!(!s.about(&s.coverage("Taleb on fat tails: fragility hides in the tails")));
        assert!(s.about(&s.coverage("the disk is full again: 100 GB free, fat build caches")));
        let insult = Subject::of("you retarded fuck, stop", Some(&vocab));
        assert!(!insult.about(&insult.coverage("fuck this, retarded fuck")));
    }

    #[test]
    fn calibration_matches_calibrated() {
        assert_eq!(key("calibration"), key("calibrated"));
        assert_eq!(key("running"), key("run"));
        assert_eq!(key("settings"), key("setting"));
    }

    #[test]
    fn passage_holds_the_subject_words() {
        let s = Subject::of("symlink build folder", Some(&store()));
        let text = format!(
            "{}\nhe talked about sim linking a build folder so his swarm builds once\n{}",
            "unrelated words ".repeat(100),
            "other words ".repeat(100)
        );
        let p = s.passage(&text, 300);
        assert!(p.contains("sim linking a build folder"), "{p}");
        assert!(p.chars().count() <= 302);
    }
}
