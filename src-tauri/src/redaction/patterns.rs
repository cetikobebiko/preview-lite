// Copyright (c) 2026 ArtCraft Team and the PdfCraft contributors.
// Licensed under the MIT License; see src-tauri/licenses/pdfcraft.txt.
//
// Ported from PdfCraft 0.14.0, crates/redact/src/patterns.rs (MIT OR Apache-2.0, used under
// MIT). Changes from the original: rewritten for Rust edition 2021 (no let chains); the
// English `Pattern::label` and the word-list helper (`word_list`, `MAX_WORDS`,
// `MAX_WORD_CHARS`) removed, since the scan panel names the patterns and has no word lists.

//! Search & Redact patterns (Acrobat's Find Text ▸ Patterns): phone numbers, email addresses,
//! credit card numbers, US Social Security numbers, dates, Turkish ID numbers (TC Kimlik) and
//! IBANs. Each matcher works on a page's text as characters and returns character ranges;
//! callers map them to glyphs and areas.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pattern {
    Phone,
    Email,
    CreditCard,
    Ssn,
    Date,
    TcKimlik,
    Iban,
}

pub const PATTERNS: [Pattern; 7] = [
    Pattern::Phone,
    Pattern::Email,
    Pattern::CreditCard,
    Pattern::Ssn,
    Pattern::Date,
    Pattern::TcKimlik,
    Pattern::Iban,
];

impl Pattern {
    pub fn id(self) -> &'static str {
        match self {
            Pattern::Phone => "phone",
            Pattern::Email => "email",
            Pattern::CreditCard => "credit-card",
            Pattern::Ssn => "ssn",
            Pattern::Date => "date",
            Pattern::TcKimlik => "tc-kimlik",
            Pattern::Iban => "iban",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        PATTERNS.into_iter().find(|p| p.id() == id)
    }
}

fn digit(c: Option<&char>) -> bool {
    c.is_some_and(char::is_ascii_digit)
}

fn word(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

/// Digits and the separators allowed between them, from `start`: (end, digit count).
fn digit_run(s: &[char], start: usize, seps: &[char], max_len: usize) -> (usize, usize) {
    let (mut i, mut n) = (start, 0);
    while i < s.len() && i - start < max_len {
        let c = s[i];
        if c.is_ascii_digit() {
            n += 1;
        } else if !(seps.contains(&c)
            && (digit(s.get(i + 1)) || s.get(i + 1) == Some(&'('))
            // A slash only ever joins two digits ("0426/123456").
            && (c != '/' || digit(s.get(i + 1)) && digit(i.checked_sub(1).and_then(|p| s.get(p))))
            || (c == '(' || c == ')') && seps.contains(&c))
        {
            break;
        }
        i += 1;
    }
    // Never end on a separator.
    while i > start && !s[i - 1].is_ascii_digit() {
        i -= 1;
    }
    (i, n)
}

/// Whether the separated digit run goes on past `k` in the direction `step` (1 or −1): the next
/// digit after `k` is reached through separators only.
fn run_continues(s: &[char], k: usize, step: isize, seps: &[char]) -> bool {
    let mut j = k;
    loop {
        let Some(c) = j.checked_add_signed(step).and_then(|j| s.get(j)) else {
            return false;
        };
        if c.is_ascii_digit() {
            return true;
        }
        if !seps.contains(c) {
            return false;
        }
        j = j.wrapping_add_signed(step);
    }
}

/// Words that label the number after them as a phone number, lowercased ("Tel.", "cell.", "Fax:").
const PHONE_LABELS: [&str; 24] = [
    "tel",
    "tél",
    "tele",
    "telefon",
    "telefono",
    "teléfono",
    "telephone",
    "téléphone",
    "phone",
    "ph",
    "cell",
    "cel",
    "cellulare",
    "cellphone",
    "mobile",
    "mob",
    "mobil",
    "móvil",
    "movil",
    "handy",
    "fax",
    "tlf",
    "telf",
    "gsm",
];

/// Whether the text before `i` is a phone label, with one to four spaces, colons or dots between.
fn labelled(s: &[char], i: usize) -> bool {
    let before = |k: usize| k.checked_sub(1).and_then(|p| s.get(p)).copied();
    let mut j = i;
    while i - j < 4 && before(j).is_some_and(|c| matches!(c, ' ' | ':' | '.' | '\u{a0}')) {
        j -= 1;
    }
    let end = j;
    while end - j < 12 && before(j).is_some_and(char::is_alphabetic) {
        j -= 1;
    }
    if end == i || before(j).is_some_and(char::is_alphanumeric) {
        return false;
    }
    let label: String = s
        .get(j..end)
        .unwrap_or_default()
        .iter()
        .flat_map(|c| c.to_lowercase())
        .collect();
    PHONE_LABELS.contains(&label.as_str())
}

fn phone(s: &[char], i: usize) -> Option<usize> {
    const SEPS: [char; 5] = [' ', '-', '.', '(', ')'];
    // A slash joins the area code to the number in Italian and German landlines ("0426/123456").
    const RUN_SEPS: [char; 6] = [' ', '-', '.', '(', ')', '/'];
    let start_ok = s[i] == '+' && digit(s.get(i + 1))
        || s[i] == '(' && digit(s.get(i + 1))
        || s[i].is_ascii_digit();
    if !start_ok
        || word(i.checked_sub(1).and_then(|p| s.get(p)))
        || s.get(i.wrapping_sub(1)) == Some(&'+')
    {
        return None;
    }
    // A phone number is a whole run of digit groups. The tail of a longer one (an IBAN, a
    // company or social security number) is not a phone number, however it is grouped (#1884).
    if run_continues(s, i, -1, &SEPS) {
        return None;
    }
    let plus = s[i] == '+';
    let first = if plus { i + 1 } else { i };
    let (end, n) = digit_run(s, first, &RUN_SEPS, 28);
    let run = s.get(first..end)?;
    let seps = run.iter().filter(|c| !c.is_ascii_digit()).count();
    // Grouped by at least one separator, or labelled ("cell. 3451234567", #3205), so plain
    // numbers never match; nor does the head of a run too long to be a phone number.
    if seps == 0 && !labelled(s, i)
        || digit(s.get(end))
        || run_continues(s, end.checked_sub(1)?, 1, &SEPS)
    {
        return None;
    }
    let slash = run.contains(&'/');
    // Italian geographic numbers retain their initial 0 after +39. For a labelled number,
    // apply the national slash rule after that country code and an optional separating space.
    // AGCOM's E.164 plan gives geographic numbers 6 to 11 national digits (#3205).
    let slash_run = if plus && slash {
        if !labelled(s, i) || !(8..=13).contains(&n) {
            return None;
        }
        let national = run.strip_prefix(&['3', '9'])?;
        national.strip_prefix(&[' ']).unwrap_or(national)
    } else {
        run
    };
    // Only an area code beginning with 0 takes a slash, so "2024/123456" is no phone number;
    // and only one, right after it (not "0426/12/3456" or "0426 12/3456").
    if run.iter().filter(|c| **c == '/').count() > 1
        || slash
            && (slash_run.first() != Some(&'0')
                || !digit(slash_run.get(1))
                || !slash_run
                    .iter()
                    .take_while(|c| **c != '/')
                    .all(char::is_ascii_digit))
    {
        return None;
    }
    let ok = if plus {
        // E.164: a `+` country code and up to 15 digits in all ("+49 2151 123456").
        (8..=15).contains(&n)
    } else {
        // North American: 10 digits, 11 with a country code ("(555) 123-4567").
        let nanp = (10..=11).contains(&n) && !slash;
        // National with a trunk 0 and 6–14 more digits ("0211 123456", "01 23 45 67 89").
        // The first group needs two digits so decimals ("0.1234567") don't match, and
        // day-first dates ("01.10.2026") are left to the date pattern.
        let mut digits = run.iter().skip_while(|c| !c.is_ascii_digit());
        let trunk_zero = digits.clone().next() == Some(&'0');
        let lead = digits.by_ref().take_while(|c| c.is_ascii_digit()).count();
        let trunk = trunk_zero && (7..=15).contains(&n) && lead >= 2 && date(s, i).is_none();
        nanp || trunk
    };
    ok.then_some(end - i)
}

/// Scripts written without spaces between words (Chinese, Japanese, Korean, Thai, …): text in
/// them often runs straight into an address, so their letters never count as part of one.
fn spaceless(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1100..=0x11FF | 0x1780..=0x17FF | 0x2E80..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF
    )
}

/// A letter or digit of an address: ASCII, or of any script written with spaces, so
/// internationalized addresses (RFC 6531, IDN) such as "ayşe@örnek.com.tr" match.
fn address_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c.is_alphanumeric() && !spaceless(c)
}

fn email(s: &[char], i: usize) -> Option<usize> {
    let local = |c: &char| address_char(*c) || "._%+-".contains(*c);
    // A match starts at the first character of a run of local characters, which may be
    // punctuation ("_admin@host.com"), but the run needs a letter or digit.
    if !local(&s[i]) || i.checked_sub(1).and_then(|p| s.get(p)).is_some_and(local) {
        return None;
    }
    let mut j = i;
    while j < s.len() && local(&s[j]) {
        j += 1;
    }
    if s.get(j) != Some(&'@') || !s[i..j].iter().any(|c| address_char(*c)) {
        return None;
    }
    let d0 = j + 1;
    let mut k = d0;
    while k < s.len()
        && (address_char(s[k])
            || s[k] == '-'
            || s[k] == '.' && s.get(k + 1).is_some_and(|c| address_char(*c)))
    {
        k += 1;
    }
    let domain: String = s[d0..k].iter().collect();
    let tld = domain.rsplit('.').next().unwrap_or("");
    (domain.contains('.') && tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic))
        .then_some(k - i)
}

fn luhn(digits: &[u32]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(k, d)| {
            if k % 2 == 1 {
                let x = d * 2;
                if x > 9 {
                    x - 9
                } else {
                    x
                }
            } else {
                *d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

fn credit_card(s: &[char], i: usize) -> Option<usize> {
    if !s[i].is_ascii_digit() || digit(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    // Room for the longest card (19 digits in groups, 23 characters) and a tail of up to four digits.
    let (end, n) = digit_run(s, i, &[' ', '-'], 29);
    // A run longer than that is some other, longer number.
    if end == i || run_continues(s, end - 1, 1, &[' ', '-']) {
        return None;
    }
    // The longest run may carry a trailing number (an expiry, a year, a CVV), so try it and then
    // each shorter run ending at a group boundary, longest first. The dropped tail is at most four
    // digits, so a longer number (an IBAN's digits) doesn't match on a prefix.
    let mut count = n;
    for e in (i + 1..=end).rev() {
        if n - count > 4 {
            break;
        }
        if !s.get(e - 1).is_some_and(char::is_ascii_digit) {
            continue;
        }
        let boundary = if e == end {
            !digit(s.get(end))
        } else {
            matches!(s.get(e), Some(' ' | '-'))
        };
        if boundary && (13..=19).contains(&count) {
            let digits: Vec<u32> = s[i..e].iter().filter_map(|c| c.to_digit(10)).collect();
            if luhn(&digits) {
                return Some(e - i);
            }
        }
        count = count.saturating_sub(1);
    }
    None
}

fn ssn(s: &[char], i: usize) -> Option<usize> {
    if digit(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    let g = |from: usize, n: usize| (from..from + n).all(|k| digit(s.get(k)));
    let sep = |k: usize| matches!(s.get(k), Some('-' | ' '));
    if !(g(i, 3) && sep(i + 3) && g(i + 4, 2) && sep(i + 6) && g(i + 7, 4)) || digit(s.get(i + 11))
    {
        return None;
    }
    let area: String = s[i..i + 3].iter().collect();
    (area != "000" && area != "666" && !area.starts_with('9')).then_some(11)
}

/// Month names the date pattern knows: English, then the languages whose dates are written
/// "5 Ekim 2024" / "5. Oktober 2024" (day, month name, year).
const MONTHS: [[&str; 12]; 5] = [
    [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ],
    [
        "ocak", "şubat", "mart", "nisan", "mayıs", "haziran", "temmuz", "ağustos", "eylül", "ekim",
        "kasım", "aralık",
    ],
    [
        "januar",
        "februar",
        "märz",
        "april",
        "mai",
        "juni",
        "juli",
        "august",
        "september",
        "oktober",
        "november",
        "dezember",
    ],
    [
        "janvier",
        "février",
        "mars",
        "avril",
        "mai",
        "juin",
        "juillet",
        "août",
        "septembre",
        "octobre",
        "novembre",
        "décembre",
    ],
    [
        "gennaio",
        "febbraio",
        "marzo",
        "aprile",
        "maggio",
        "giugno",
        "luglio",
        "agosto",
        "settembre",
        "ottobre",
        "novembre",
        "dicembre",
    ],
];

/// Abbreviations that may end in a full stop: English and Turkish ("Oca.", "Şub", "Ağu").
const MONTH_ABBREVIATIONS: [[&str; 12]; 2] = [
    [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ],
    [
        "oca", "şub", "mar", "nis", "may", "haz", "tem", "ağu", "eyl", "eki", "kas", "ara",
    ],
];

/// One lowercase character for `c`, with Turkish dotted and dotless i the same as i, so
/// "MAYIS", "Mayıs" and "EKİM" match and every character stays one character.
fn fold(c: char) -> char {
    match c {
        'I' | '\u{130}' | '\u{131}' => 'i',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// Characters `name` covers at `i`, when it stands there as a whole word (any case).
fn word_at(s: &[char], i: usize, name: &str) -> Option<usize> {
    let mut n = 0;
    for c in name.chars() {
        if s.get(i + n).copied().map(fold) != Some(fold(c)) {
            return None;
        }
        n += 1;
    }
    (!s.get(i + n).is_some_and(|c| c.is_alphabetic())).then_some(n)
}

/// A month name or its abbreviation (optionally with a full stop) at `i`.
fn month(s: &[char], i: usize) -> Option<usize> {
    if word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    if let Some(n) = MONTHS
        .iter()
        .flatten()
        .filter_map(|m| word_at(s, i, m))
        .max()
    {
        return Some(n);
    }
    let n = MONTH_ABBREVIATIONS
        .iter()
        .flatten()
        .find_map(|m| word_at(s, i, m))?;
    Some(if s.get(i + n) == Some(&'.') { n + 1 } else { n })
}

fn number(s: &[char], i: usize, min: usize, max: usize) -> Option<usize> {
    let n = s[i.min(s.len())..]
        .iter()
        .take(max + 1)
        .take_while(|c| c.is_ascii_digit())
        .count();
    (n >= min && n <= max).then_some(n)
}

fn date(s: &[char], i: usize) -> Option<usize> {
    if word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    let spaces = |k: usize| {
        s[k.min(s.len())..]
            .iter()
            .take_while(|c| **c == ' ')
            .count()
    };
    // Numeric: m/d/yy(yy), m-d-yyyy, d.m.yyyy, yyyy-mm-dd.
    if let Some(a) = number(s, i, 1, 4) {
        let sep = s.get(i + a).copied();
        if matches!(sep, Some('-'..='/')) && (a <= 2 || a == 4) {
            if let Some(b) = number(s, i + a + 1, 1, 2) {
                let (min, max) = if a == 4 { (1, 2) } else { (2, 4) };
                if s.get(i + a + 1 + b).copied() == sep {
                    if let Some(c) = number(s, i + a + b + 2, min, max) {
                        if !digit(s.get(i + a + b + 2 + c)) {
                            return Some(a + b + c + 2);
                        }
                    }
                }
            }
        }
        // "5 January 2024", "5 Ekim 2024", "5. Oktober 2024".
        let day = i + a + usize::from(s.get(i + a) == Some(&'.'));
        let k = day + spaces(day);
        if a <= 2 && k > day {
            if let Some(m) = month(s, k) {
                let k2 = k + m + spaces(k + m);
                if let Some(y) = number(s, k2, 4, 4) {
                    return Some(k2 + y - i);
                }
            }
        }
        return None;
    }
    // "January 5, 2024" / "Jan. 5 2024".
    let m = month(s, i)?;
    let k = i + m + spaces(i + m);
    let d = number(s, k, 1, 2)?;
    let mut k2 = k + d;
    if s.get(k2) == Some(&',') {
        k2 += 1;
    }
    k2 += spaces(k2);
    let y = number(s, k2, 4, 4)?;
    Some(k2 + y - i)
}

fn joined_digit_separator(s: &[char], sep_idx: usize, adjacent_idx: Option<usize>) -> bool {
    matches!(s.get(sep_idx), Some('-' | '.' | '/')) && digit(adjacent_idx.and_then(|k| s.get(k)))
}

/// Turkish Republic identification number (T.C. Kimlik Numarası): 11 contiguous ASCII digits on
/// strict boundaries, non-zero leading digit, and both standard modulo-10 check digits.
fn tc_kimlik(s: &[char], i: usize) -> Option<usize> {
    if i + 11 > s.len() {
        return None;
    }
    let prev = i.checked_sub(1).and_then(|p| s.get(p));
    let next = s.get(i + 11);
    if word(prev) || word(next) || prev == Some(&'+') {
        return None;
    }
    // Reject digit sub-runs directly joined by numeric separators (e.g. "123-10000000146",
    // "10000000146-123", "10000000146.50", "0426/10000000146") so phone/card/IBAN fragments
    // never match.
    if i > 0 && joined_digit_separator(s, i - 1, i.checked_sub(2)) {
        return None;
    }
    if joined_digit_separator(s, i + 11, Some(i + 12)) {
        return None;
    }

    let mut d = [0_i32; 11];
    for (k, ch) in s[i..i + 11].iter().enumerate() {
        d[k] = ch.to_digit(10)? as i32;
    }
    if d[0] == 0 {
        return None;
    }
    let odd = d[0] + d[2] + d[4] + d[6] + d[8];
    let even = d[1] + d[3] + d[5] + d[7];
    if (odd * 7 - even).rem_euclid(10) != d[9] {
        return None;
    }
    let sum_first_10: i32 = d[..10].iter().sum();
    if sum_first_10 % 10 != d[10] {
        return None;
    }
    Some(11)
}

/// Official ISO 13616 IBAN lengths by two-letter uppercase country code.
fn iban_country_length(c0: char, c1: char) -> Option<usize> {
    match (c0, c1) {
        ('A', 'D') => Some(24),
        ('A', 'E') => Some(23),
        ('A', 'L') => Some(28),
        ('A', 'T') => Some(20),
        ('A', 'Z') => Some(28),
        ('B', 'A') => Some(20),
        ('B', 'E') => Some(16),
        ('B', 'G') => Some(22),
        ('B', 'H') => Some(22),
        ('B', 'I') => Some(27),
        ('B', 'R') => Some(29),
        ('B', 'Y') => Some(28),
        ('C', 'H') => Some(21),
        ('C', 'R') => Some(22),
        ('C', 'Y') => Some(28),
        ('C', 'Z') => Some(24),
        ('D', 'E') => Some(22),
        ('D', 'J') => Some(27),
        ('D', 'K') => Some(18),
        ('D', 'O') => Some(28),
        ('E', 'E') => Some(20),
        ('E', 'G') => Some(29),
        ('E', 'S') => Some(24),
        ('F', 'I') => Some(18),
        ('F', 'K') => Some(18),
        ('F', 'O') => Some(18),
        ('F', 'R') => Some(27),
        ('G', 'B') => Some(22),
        ('G', 'E') => Some(22),
        ('G', 'I') => Some(23),
        ('G', 'L') => Some(18),
        ('G', 'R') => Some(27),
        ('G', 'T') => Some(28),
        ('H', 'R') => Some(21),
        ('H', 'U') => Some(28),
        ('I', 'E') => Some(22),
        ('I', 'L') => Some(23),
        ('I', 'Q') => Some(23),
        ('I', 'S') => Some(26),
        ('I', 'T') => Some(27),
        ('J', 'O') => Some(30),
        ('K', 'W') => Some(30),
        ('K', 'Z') => Some(20),
        ('L', 'B') => Some(28),
        ('L', 'C') => Some(32),
        ('L', 'I') => Some(21),
        ('L', 'T') => Some(20),
        ('L', 'U') => Some(20),
        ('L', 'V') => Some(21),
        ('L', 'Y') => Some(25),
        ('M', 'C') => Some(27),
        ('M', 'D') => Some(24),
        ('M', 'E') => Some(22),
        ('M', 'K') => Some(19),
        ('M', 'N') => Some(20),
        ('M', 'R') => Some(27),
        ('M', 'T') => Some(31),
        ('M', 'U') => Some(30),
        ('N', 'I') => Some(28),
        ('N', 'L') => Some(18),
        ('N', 'O') => Some(15),
        ('O', 'M') => Some(23),
        ('P', 'K') => Some(24),
        ('P', 'L') => Some(28),
        ('P', 'S') => Some(29),
        ('P', 'T') => Some(25),
        ('Q', 'A') => Some(29),
        ('R', 'O') => Some(24),
        ('R', 'S') => Some(22),
        ('R', 'U') => Some(33),
        ('S', 'A') => Some(24),
        ('S', 'C') => Some(31),
        ('S', 'D') => Some(18),
        ('S', 'E') => Some(24),
        ('S', 'I') => Some(19),
        ('S', 'K') => Some(24),
        ('S', 'M') => Some(27),
        ('S', 'O') => Some(23),
        ('S', 'T') => Some(25),
        ('S', 'V') => Some(28),
        ('T', 'L') => Some(23),
        ('T', 'N') => Some(24),
        ('T', 'R') => Some(26),
        ('U', 'A') => Some(29),
        ('V', 'A') => Some(22),
        ('V', 'G') => Some(24),
        ('X', 'K') => Some(20),
        ('Y', 'E') => Some(30),
        _ => None,
    }
}

/// ISO 7064 Mod-97-10 IBAN checksum: move the first four characters to the end, expand letters
/// `A..=Z` to `10..=35`, and require remainder `1` modulo 97.
fn iban_mod97_valid(iban: &[char]) -> bool {
    let mut acc: u32 = 0;
    for &c in iban[4..].iter().chain(&iban[..4]) {
        if c.is_ascii_digit() {
            acc = (acc * 10 + (c as u32 - '0' as u32)) % 97;
        } else if c.is_ascii_uppercase() {
            acc = (acc * 100 + 10 + (c as u32 - 'A' as u32)) % 97;
        } else {
            return false;
        }
    }
    acc == 1
}

/// International Bank Account Number (ISO 13616) with country-specific length and ISO 7064
/// Mod-97-10 checksum validation.
fn iban(s: &[char], i: usize) -> Option<usize> {
    if word(i.checked_sub(1).and_then(|p| s.get(p))) {
        return None;
    }
    let c0 = *s.get(i)?;
    let c1 = *s.get(i + 1)?;
    let expected_len = iban_country_length(c0, c1)?;
    let k0 = *s.get(i + 2)?;
    let k1 = *s.get(i + 3)?;
    if !k0.is_ascii_digit() || !k1.is_ascii_digit() {
        return None;
    }
    // ISO 13616 check digits are computed as 98 - (n mod 97), so 00, 01, and 99 are invalid.
    if matches!((k0, k1), ('0', '0') | ('0', '1') | ('9', '9')) {
        return None;
    }

    let mut buf = ['\0'; 34];
    buf[0] = c0;
    buf[1] = c1;
    buf[2] = k0;
    buf[3] = k1;
    let mut count = 4;
    let mut j = i + 4;
    let mut prev_sep = false;

    while count < expected_len && j < s.len() {
        let c = s[j];
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            buf[count] = c;
            count += 1;
            prev_sep = false;
            j += 1;
        } else if matches!(c, ' ' | '-') && !prev_sep {
            prev_sep = true;
            j += 1;
        } else {
            break;
        }
    }

    if count != expected_len || word(s.get(j)) {
        return None;
    }

    iban_mod97_valid(&buf[..count]).then_some(j - i)
}

/// Character ranges of `text` matching `pattern`.
pub fn find(pattern: Pattern, text: &[char]) -> Vec<Range<usize>> {
    let f: fn(&[char], usize) -> Option<usize> = match pattern {
        Pattern::Phone => phone,
        Pattern::Email => email,
        Pattern::CreditCard => credit_card,
        Pattern::Ssn => ssn,
        Pattern::Date => date,
        Pattern::TcKimlik => tc_kimlik,
        Pattern::Iban => iban,
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        match f(text, i) {
            Some(n) if n > 0 => {
                out.push(i..i + n);
                i += n;
            }
            _ => i += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(p: Pattern, s: &str) -> Vec<String> {
        let c: Vec<char> = s.chars().collect();
        find(p, &c)
            .into_iter()
            .map(|r| c[r].iter().collect())
            .collect()
    }

    #[test]
    fn phone_numbers() {
        assert_eq!(
            found(
                Pattern::Phone,
                "Call (555) 123-4567 or 555.987.6543, +1 555 222 3333; not 12345 or 5551234567890"
            ),
            ["(555) 123-4567", "555.987.6543", "+1 555 222 3333"]
        );
        // #525: international numbers match whole; "+49" used to stay visible.
        assert_eq!(
            found(Pattern::Phone, "Tel. +49 2151 123456."),
            ["+49 2151 123456"]
        );
        assert_eq!(
            found(Pattern::Phone, "+44 20 7946 0018, +33 1 23 45 67 89, +49 (0) 2151 123456, (0211) 123456, 030 12345678, 01 23 45 67 89"),
            ["+44 20 7946 0018", "+33 1 23 45 67 89", "+49 (0) 2151 123456", "(0211) 123456", "030 12345678", "01 23 45 67 89"]
        );
        // Not phone numbers: day-first dates, decimals, unseparated, too short or too long.
        assert_eq!(
            found(
                Pattern::Phone,
                "on 01.10.2026 or 09-10-2026, ratio 0.1234567, id 0211123456, +4921511234567, +1 234 567, 0211 12, +49 1234 5678 9012 3456"
            ),
            Vec::<String>::new()
        );
    }

    /// #3205: Italian numbers written with a slash, and, after a phone label, without separators.
    #[test]
    fn slashed_and_labelled_unseparated_phone_numbers() {
        let lines = [
            "A tel. 0426 123456",
            "B tel. +39 0426 123456",
            "C cell. 345 1234567",
            "D cell. 3451234567",
            "E tel. 0426/123456",
            "F cell. 345.123.4567",
            "G tel. 0426.123456",
            "H cell. +393451234567",
            "Fax: 0211123456",
            "Telefono 0426/123456",
        ];
        assert_eq!(
            found(Pattern::Phone, &lines.join("\n")),
            [
                "0426 123456",
                "+39 0426 123456",
                "345 1234567",
                "3451234567",
                "0426/123456",
                "345.123.4567",
                "0426.123456",
                "+393451234567",
                "0211123456",
                "0426/123456"
            ]
        );
        // Without a label, or after a word that only ends like one, unseparated numbers stay
        // unmarked; a slash needs a trunk 0 and digits on both sides, and dates stay dates.
        assert_eq!(
            found(
                Pattern::Phone,
                "id 0211123456, +4921511234567, hotel 3451234567, prot. 2024/123456, on 01/10/2026, \
                 tel. 12345, tel 0426/ 123456, +39 0426/123456, tel 0426/12/3456, tel 0426 12/3456"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    /// Labelled Italian geographic numbers match completely while dates and other digit runs stay unmarked.
    fn labelled_italian_international_slash_numbers_match_whole() {
        for (text, number) in [
            ("tel. +39 0426/123456", "+39 0426/123456"),
            ("Fax: +390426/123456", "+390426/123456"),
            ("Telefono +39 02/12345678", "+39 02/12345678"),
            ("tel. +39 02/1234", "+39 02/1234"),
            ("tel. +39 0426/1234567", "+39 0426/1234567"),
        ] {
            assert_eq!(found(Pattern::Phone, text), [number], "{text}");
        }
        for text in [
            "+39 0426/123456",
            "tel. +39 2024/123456",
            "tel. +39 0/123456789",
            "tel. +39 0426/12/3456",
            "tel. +39 0426 12/3456",
            "tel. +39 0426/ 123456",
            "tel. +39 02/123",
            "tel. +39 0426/12345678",
            "tel. +39 0426/1234567890",
            "tel. +39  0426/123456",
            "tel. +39-0426/123456",
            "tel. +39 -0426/123456",
            "tel. +40 0426/123456",
            "protocol 2024/123456",
            "on 01/10/2026",
        ] {
            assert!(found(Pattern::Phone, text).is_empty(), "{text}");
        }
    }

    #[test]
    fn the_tail_of_a_longer_number_is_not_a_phone_number() {
        // #1884: the last groups of a French social security number, an IBAN and a SIRET used
        // to be marked as phone numbers (and the start left visible). Example numbers.
        for s in [
            "NIR 1 85 05 78 006 084 36 end",
            "IBAN FR76 3000 6000 0112 3456 7890 189",
            "SIRET 123 456 782 00010",
        ] {
            assert_eq!(found(Pattern::Phone, s), Vec::<String>::new(), "{s}");
        }
        assert_eq!(
            found(Pattern::Phone, "tel 01 23 45 67 89 / +33 1 23 45 67 89"),
            ["01 23 45 67 89", "+33 1 23 45 67 89"]
        );
        // Nor the head of a run too long to be one: 28 characters in, this one still goes on.
        assert_eq!(
            found(Pattern::Phone, "01 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn emails() {
        assert_eq!(
            found(
                Pattern::Email,
                "Write to ada.lovelace+pdf@example.co.uk, or bob@host (no TLD) or x@y.z."
            ),
            ["ada.lovelace+pdf@example.co.uk"]
        );
    }

    #[test]
    fn emails_with_a_leading_punctuation_character() {
        for lead in ["_", "-", ".", "%", "+"] {
            let address = format!("{lead}john@example.com");
            assert_eq!(
                found(Pattern::Email, &format!("Write to {address} now")),
                [address.as_str()],
                "lead {lead:?}"
            );
        }
        // A run of local characters is still matched whole, never from its middle.
        assert_eq!(
            found(Pattern::Email, "a.b@x.com, foo_john@example.com"),
            ["a.b@x.com", "foo_john@example.com"]
        );
        // Punctuation alone is no local part.
        assert_eq!(
            found(Pattern::Email, "Write to ..@example.com or -@example.com"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn internationalized_emails() {
        assert_eq!(
            found(Pattern::Email, "Yazın: ayşe.yılmaz@örnek.com.tr, ÇAĞLAR@ŞİRKET.COM.TR; müller@bücher.de, иван@пример.рф, josé@correo.es."),
            ["ayşe.yılmaz@örnek.com.tr", "ÇAĞLAR@ŞİRKET.COM.TR", "müller@bücher.de", "иван@пример.рф", "josé@correo.es"]
        );
        // Text in scripts without spaces stays out of the address around it.
        assert_eq!(
            found(
                Pattern::Email,
                "メールはtaro@example.jpまで、联系support@example.cn谢谢"
            ),
            ["taro@example.jp", "support@example.cn"]
        );
        // Still no address without a dot in the domain or with a one-letter or numeric TLD.
        assert_eq!(
            found(Pattern::Email, "ayşe@örnek, ş@ğ.ü, kişi@alan.123, a@b.c"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn credit_cards_need_a_valid_checksum() {
        assert_eq!(
            found(
                Pattern::CreditCard,
                "Visa 4111 1111 1111 1111, bad 4111 1111 1111 1112, amex 3782-822463-10005"
            ),
            ["4111 1111 1111 1111", "3782-822463-10005"]
        );
    }

    #[test]
    fn credit_card_followed_by_another_number() {
        for tail in ["12/26", "2026", "123", "12 26"] {
            assert_eq!(
                found(
                    Pattern::CreditCard,
                    &format!("Card 4111 1111 1111 1111 {tail}")
                ),
                ["4111 1111 1111 1111"],
                "tail {tail}"
            );
        }
        assert_eq!(
            found(Pattern::CreditCard, "Card 3782-822463-10005 123"),
            ["3782-822463-10005"]
        );
        // A run that is not a card at any group boundary still matches nothing.
        assert_eq!(
            found(Pattern::CreditCard, "Card 4111 1111 1111 1112 12/26"),
            Vec::<String>::new()
        );
        // A longer grouped number doesn't match on a card-shaped prefix.
        assert_eq!(
            found(Pattern::CreditCard, "IBAN 4111 1111 1111 1111 0000 0000"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn social_security_numbers() {
        assert_eq!(
            found(Pattern::Ssn, "SSN 123-45-6789 and 123 45 6789; invalid 000-12-3456, 666-12-3456, 912-12-3456, 1234-56-7890"),
            ["123-45-6789", "123 45 6789"]
        );
    }

    #[test]
    fn dates() {
        assert_eq!(
            found(Pattern::Date, "Due 10/01/2026, 2026-10-01, 1.10.26, March 5, 2024, Jan. 7 2025 and 5 June 2023; not 10/2026 or Mayday 12"),
            ["10/01/2026", "2026-10-01", "1.10.26", "March 5, 2024", "Jan. 7 2025", "5 June 2023"]
        );
    }

    #[test]
    fn dates_with_turkish_month_names_in_any_case() {
        assert_eq!(
            found(Pattern::Date, "Tarih: 10 Ekim 2026, 3 Mayıs 2025, 5 Şubat 2024, 5 ŞUBAT 2024, 3 MAYIS 2025, 1 EKİM 2026 ve 9 kasım 2023."),
            ["10 Ekim 2026", "3 Mayıs 2025", "5 Şubat 2024", "5 ŞUBAT 2024", "3 MAYIS 2025", "1 EKİM 2026", "9 kasım 2023"]
        );
        assert_eq!(
            found(
                Pattern::Date,
                "12 Oca 2024, 7 Şub. 2025, 30 Ağu 2023, 1 ARA. 2022, 2 Haz 2021"
            ),
            [
                "12 Oca 2024",
                "7 Şub. 2025",
                "30 Ağu 2023",
                "1 ARA. 2022",
                "2 Haz 2021"
            ]
        );
        // Words that only start like a month, or a month without a day and year, stay.
        assert_eq!(
            found(Pattern::Date, "5 Martı 2024, Ekimde 2026, 3 Mayısta 2025, ara 2024, Kasım ayında, 12 Aralık, Aralık 2024"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn dates_with_german_french_and_italian_month_names() {
        assert_eq!(
            found(Pattern::Date, "am 10. Oktober 2026, 3 März 2025, le 14 juillet 2024, 1 août 2023, il 25 dicembre 2022"),
            ["10. Oktober 2026", "3 März 2025", "14 juillet 2024", "1 août 2023", "25 dicembre 2022"]
        );
        // "Mai" alone, a dotted day without a month and an unknown word are not dates.
        assert_eq!(
            found(
                Pattern::Date,
                "Mai 2024, Kapitel 5. Absatz 2024, 5 Oktoberfest 2024"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn case_folding_keeps_one_character_per_character() {
        let s: Vec<char> = "\u{130}\u{131}I\u{15E}".chars().collect();
        assert_eq!(
            s.iter().copied().map(fold).collect::<String>(),
            "iii\u{15F}"
        );
    }

    #[test]
    fn tc_kimlik_valid_numbers_and_negative_mod_case() {
        // 19090909018 exercises 7 * odd < even: (1 * 7 - 36).rem_euclid(10) == (-29).rem_euclid(10) == 1.
        assert_eq!(
            found(
                Pattern::TcKimlik,
                "T.C.: 10000000146, (19090909018); 28374651994.\n98765432150"
            ),
            ["10000000146", "19090909018", "28374651994", "98765432150"]
        );
    }

    #[test]
    fn tc_kimlik_rejects_invalid_checksums_and_boundaries() {
        for invalid in [
            // Invalid 10th digit
            "10000000156",
            // Invalid 11th digit
            "10000000147",
            // All ones (passes 10th digit rule, fails 11th digit rule)
            "11111111111",
            // Leading zero
            "01000000146",
            "00000000000",
            // Embedded in 12+ digits or letters
            "110000000146",
            "100000001461",
            "A10000000146",
            "10000000146Z",
            "Ş10000000146",
            // Separator-joined digit runs (phone / card / IBAN / decimal fragments)
            "123-10000000146",
            "10000000146-123",
            "10000000146.50",
            "0426/10000000146",
            "+10000000146",
        ] {
            assert!(
                found(Pattern::TcKimlik, invalid).is_empty(),
                "expected no match for {invalid}"
            );
        }
    }

    #[test]
    fn iban_valid_tr_and_international_formats() {
        assert_eq!(
            found(
                Pattern::Iban,
                "Unspaced TR330006100519786457841326, spaced TR33 0006 1005 1978 6457 8413 26, \
                 hyphenated TR33-0006-1005-1978-6457-8413-26, alpha TR65000610051978645784ABCD."
            ),
            [
                "TR330006100519786457841326",
                "TR33 0006 1005 1978 6457 8413 26",
                "TR33-0006-1005-1978-6457-8413-26",
                "TR65000610051978645784ABCD",
            ]
        );
        // Trailing uppercase word is not consumed into the IBAN span.
        assert_eq!(
            found(Pattern::Iban, "TR33 0006 1005 1978 6457 8413 26 TUTAR"),
            ["TR33 0006 1005 1978 6457 8413 26"]
        );
        // International ISO 13616 IBANs (DE, FR, GB, NL, CH, AT, ES, IT, BE).
        assert_eq!(
            found(
                Pattern::Iban,
                "DE89 3704 0044 0532 0130 00 | FR76 3000 6000 0112 3456 7890 189 | \
                 GB29 NWBK 6016 1331 9268 19 | NL91 ABNA 0417 1643 00 | \
                 CH93 0076 2011 6238 5295 7 | AT61 1904 3002 3457 3201 | \
                 ES91 2100 0418 4502 0005 1332 | IT60 X054 2811 1010 0000 0123 456 | \
                 BE68 5390 0754 7034"
            ),
            [
                "DE89 3704 0044 0532 0130 00",
                "FR76 3000 6000 0112 3456 7890 189",
                "GB29 NWBK 6016 1331 9268 19",
                "NL91 ABNA 0417 1643 00",
                "CH93 0076 2011 6238 5295 7",
                "AT61 1904 3002 3457 3201",
                "ES91 2100 0418 4502 0005 1332",
                "IT60 X054 2811 1010 0000 0123 456",
                "BE68 5390 0754 7034",
            ]
        );
    }

    #[test]
    fn iban_rejects_invalid_checksums_check_digits_lengths_and_prefixes() {
        // Construct BBANs whose ISO 7064 mod-97 remainder is 1 with forbidden check digits 00, 01, 99.
        // Using TR330006100519786457841326 as base, verify mod-97==1 holds for these forbidden check
        // digits while the matcher still rejects them per ISO 13616.
        let mut forbidden_mod97_valid = Vec::new();
        for check in ["00", "01", "99"] {
            let candidate = (0..100)
                .map(|tail| format!("TR{check}00061005197864578413{tail:02}"))
                .find(|s| {
                    let chars: Vec<char> = s.chars().collect();
                    iban_mod97_valid(&chars)
                })
                .expect("mod-97==1 candidate exists within 100 consecutive tails");
            forbidden_mod97_valid.push(candidate);
        }

        let mut invalid_cases: Vec<&str> = vec![
            // Invalid mod-97 checksum (changed check digit & changed BBAN digit)
            "TR340006100519786457841326",
            "TR33 0006 1005 1978 6457 8413 27",
            "DE88 3704 0044 0532 0130 00",
            // Wrong length for country (too short / too long / extra trailing char)
            "TR33000610051978645784132",
            "TR3300061005197864578413269",
            "TR330006100519786457841326X",
            "TR33 0006 1005 1978 6457 8413 269",
            "DE89 3704 0044 0532 0130 0",
            "DE89 3704 0044 0532 0130 001",
            // Unknown country prefix
            "XX330006100519786457841326",
            "ZZ89370400440532013000",
            // Lowercase prose
            "tr330006100519786457841326",
            "Tr33 0006 1005 1978 6457 8413 26",
            "TR33000610051978645784abcd",
            // Embedded without word boundary
            "IBANTR330006100519786457841326",
            // Double separator
            "TR33  0006 1005 1978 6457 8413 26",
            "TR33--0006-1005-1978-6457-8413-26",
        ];
        for s in &forbidden_mod97_valid {
            invalid_cases.push(s.as_str());
        }

        for invalid in invalid_cases {
            assert!(
                found(Pattern::Iban, invalid).is_empty(),
                "expected no match for {invalid}"
            );
        }
    }
}
