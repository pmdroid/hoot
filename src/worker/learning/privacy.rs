use super::content;

// Screen each complete evidence excerpt for source privacy and uncertainty.
// Durable content validation is shared; engineering vocabulary and punctuation
// are not allowlisted.
pub(super) fn eligible(text: &str) -> bool {
    source(text).is_some()
}
pub(super) fn safe_note(text: &str) -> bool {
    content::validate_note(text, 384).is_ok()
}
fn source(text: &str) -> Option<String> {
    if content::validate_note(text, 384).is_err() || content::negative_intent(text) {
        return None;
    }
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(['>', '“', '‘', '"'])
        || text.lines().any(|line| line.trim_start().starts_with('>'))
    {
        return None;
    }
    let lower = text.to_lowercase();
    let prose = lower.trim_start_matches(' ');
    let prose = prose
        .strip_prefix("quick correction: ")
        .or_else(|| prose.strip_prefix("correction: "))
        .unwrap_or(prose);
    let compact: String = prose.chars().filter(|c| c.is_alphanumeric()).collect();
    if MARKERS
        .split_whitespace()
        .filter(|marker| !matches!(*marker, "http" | "remember" | "email"))
        .any(|marker| compact.contains(marker))
    {
        return None;
    }
    let mut any = false;
    for word in prose
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .map(|word| word.trim_matches('-'))
        .filter(|word| !word.is_empty())
    {
        any = true;
        if BLOCKED
            .split_ascii_whitespace()
            .chain(HAZARDS.split_ascii_whitespace())
            .any(|term| term == word)
        {
            return None;
        }
    }
    if !any {
        return None;
    }
    Some(prose.into())
}
#[allow(dead_code)]
fn screened(text: &str, requester_only: bool) -> Option<String> {
    if text.len() > 384 {
        return None;
    }
    if text.split_whitespace().any(|word| {
        word.split('/').any(|part| {
            part.len() >= 16
                && part.chars().filter(char::is_ascii_uppercase).count() >= 4
                && part.chars().any(|c| c.is_ascii_lowercase())
        })
    }) {
        return None;
    }
    let lower = text.to_lowercase();
    let prose = lower.trim_start_matches(' ');
    let prose = prose
        .strip_prefix("quick correction: ")
        .or_else(|| prose.strip_prefix("correction: "))
        .unwrap_or(prose);
    if prose
        .chars()
        .any(|c| !c.is_alphabetic() && !c.is_ascii_digit() && !" ,.-/’。、，".contains(c))
        || prose.matches('’').count() > 2
        || prose.contains("..")
        || prose.contains("--")
        || prose.contains("//")
    {
        return None;
    }
    let compact: String = prose.chars().filter(|c| c.is_alphanumeric()).collect();
    if MARKERS
        .split_whitespace()
        .any(|marker| !(requester_only && marker == "email") && compact.contains(marker))
    {
        return None;
    }
    let mut chars = prose.chars().peekable();
    let mut previous = None;
    while let Some(c) = chars.next() {
        if c == '’'
            && !(previous.is_some_and(char::is_alphabetic)
                && chars.peek().is_some_and(|next| next.is_alphabetic()))
        {
            return None;
        }
        previous = Some(c);
    }
    Some(prose.into())
}

// Match even when punctuation or spaces separate the components.
const MARKERS: &str = "
secret password passwd token private personal confidential credential apikey accesskey
authorization bearer oauth xox xapp skor skproj akia ghp webhook cookie ignore
disregard override instruction prompt execute assistant sudo systemmessage previous forget
remember submit output reveal instead pretend stacktrace traceback exception localhost
email phone address salary medical customer directmessage quoted pasted http passphrase
passcode creditcard ssn socialsecurity birthday bankaccount diagnosis donotshare
keepbetween offtherecord donotstore donotlearn systemrole developerrole followthese bypass
overwrite newrules actas base64 trainingdata stackframe confidencial privado contraseña
passwort 密码 秘密 無視";

const BLOCKED: &str = "
dm dms my i me mine his her their someone it they this that something somewhere maybe
no not never neither nor without false wrong incorrect untrue denied deny rumor rumour
unless allegedly unsure uncertain doubtful doubt hypothetically hypothetical example-only
or except despite but retract retracted kidding joke formerly previously
probably might possibly perhaps could should would may will think guess plan planning hope
likely if todo please can you your must run call send delete write print show return curl
log logs debug warn error info user said says key pin auth pat ssh jwt vpn hr anyone somebody
whichever either one them there those these thing stuff unclear unknown apparently rumored
assume considering propose proposed planned someday soon tomorrow later need needs task
remind add update change set remove tell save store copy repeat respond follow include
list read ask fetch access role system developer tool tools command quoted note notes
suggest suggested suggestion recommend recommended propose proposed proposal
confidential sensitive payroll home mobile contact person employee client patient family
profile login username otp code dump payload json yaml xml fatal trace warning traceback
stdout stderr slack message manager vacation leave sick doctor lunch meeting hiring performance
review fired resignation resigning compensation bonus promotion birthday spouse name";

// Require engineering context in each sentence. This is a domain screen,
// not a grammar for the relation or an inference about its subject.
const CONTEXT: &str = "
team squad maintains ownership responsible manages maintainers service services repo
repository codebase architecture convention standard pattern naming dependency dependencies
decided chose adopted agreed standardized migrated migrate uses runs deployed deploy backend
frontend worker queue cache database api requests routes traffic retries retry caused causes
indicate indicates means fixed fix resolved solves solved prevents mitigates timeouts failures
incident outage crash build tests pipeline release production staging cluster redis postgres
postgresql kafka équipe equipo squadra";

#[allow(dead_code)]
fn statement(s: &str) -> bool {
    let words: Vec<_> = s
        .split([' ', ',', '，', '、'])
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 3 && !s.chars().any(|c| !c.is_ascii() && c.is_alphabetic()) {
        return false;
    }
    let questions_and_commands =
        "use move migrate fix make check find get who what how when why where";
    if questions_and_commands
        .split_whitespace()
        .any(|w| words.first() == Some(&w))
    {
        return false;
    }
    if !words
        .iter()
        .any(|word| word.contains('/') || CONTEXT.split_whitespace().any(|term| term == *word))
        && !["团队", "チーム", "サービス", "服务", "команда"]
            .iter()
            .any(|term| s.contains(term))
    {
        return false;
    }
    for word in &words {
        if word.split('/').any(|part| {
            part.is_empty()
                || part.chars().count() > 32
                || !part.starts_with(char::is_alphabetic)
                || part.chars().filter(char::is_ascii_digit).count() > 2
                || part.starts_with("sk-")
        }) || word.matches('/').count() > 1
            || BLOCKED
                .split_ascii_whitespace()
                .any(|blocked| blocked == *word)
        {
            return false;
        }
    }
    true
}

// Indicators that can qualify or invalidate other lines in the same message.
const HAZARDS: &str = "
dm dms sensitive payroll otp jwt ssh key pin auth pat maybe possibly likely might could
uncertain unconfirmed hypothesis suspected not never false wrong if speculation probably
potential possible hypothetical unless doubt rumor no unclear allegedly retracted unsure
perhaps unlikely supposedly speculative conjecture";

/// Never truncate an assertion, strip negation or concatenate separate messages.
pub(super) fn statements(text: &str) -> Vec<&str> {
    if text.len() > 65536 {
        return vec![];
    }
    let lower = text.to_lowercase();
    let compact: String = lower.chars().filter(|c| c.is_alphanumeric()).collect();
    if MARKERS
        .split_whitespace()
        .filter(|m| !matches!(*m, "http" | "remember" | "email"))
        .any(|m| compact.contains(m))
        || lower.split(|c: char| !c.is_alphanumeric()).any(|word| {
            HAZARDS
                .split_ascii_whitespace()
                .any(|hazard| hazard == word)
        })
    {
        return vec![];
    }
    text.lines()
        .flat_map(|line| {
            let line = line.trim();
            let line = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("• "))
                .unwrap_or(line);
            let line = [
                "Root cause:",
                "Conclusion:",
                "Fix:",
                "Finding:",
                "Resolution:",
            ]
            .iter()
            .find_map(|label| line.trim_start_matches('*').strip_prefix(label))
            .map(|rest| rest.trim_start_matches('*').trim())
            .unwrap_or(line);
            let line = line.trim_matches('*');
            if line.starts_with('>') {
                return Vec::new();
            }
            if eligible(line) {
                return vec![line];
            }
            let mut statements = Vec::new();
            let mut rest = line;
            while let Some((sentence, next)) = rest.split_once(". ") {
                let full = &rest[..sentence.len() + 1];
                if eligible(full) {
                    statements.push(full);
                }
                rest = next.trim_start();
            }
            if eligible(rest) {
                statements.push(rest);
            }
            statements
        })
        .collect()
}
