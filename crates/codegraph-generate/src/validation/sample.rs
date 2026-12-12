//! Deterministic sample values that satisfy a field's declared constraints.
//!
//! The hurl contract (issue #1043) posts a create body and then a different
//! update body for every entity. Both must pass the request DTO's garde
//! rules, which enforce the same `.mox` constraints as the table's CHECKs.
//! The values come from, in order:
//!
//! 1. the feature's `.mox` `example` entries (the first for create, the
//!    second — or the first again — for update). They are checked against
//!    the constraints here: an example the service would reject is an error;
//! 2. a value built from the pattern: literals as written, the first
//!    readable member of each class, the first branch of each alternation,
//!    and each repetition at its minimum count, extended until `minLength`
//!    is met. The update value takes the second member/branch where one
//!    exists, so the PUT changes the row;
//! 3. without a pattern, `contract-{module}` fitted to the length bounds,
//!    and `42`/`43` clamped into the numeric bounds.
//!
//! Every generated value is verified against the compiled rule before it is
//! returned; when nothing fits, the error tells the author to add an
//! `example`.

use regex_syntax::hir::{Class, Hir, HirKind};
use rust_decimal::Decimal;

use super::pattern;

/// The declared constraints of one scalar field.
#[derive(Debug, Clone, Default)]
pub struct FieldConstraints<'a> {
    pub pattern: Option<&'a str>,
    pub min_length: Option<u64>,
    pub max_length: Option<u64>,
    pub minimum: Option<Decimal>,
    pub maximum: Option<Decimal>,
    /// The `.mox` `example` values, in declaration order.
    pub examples: &'a [serde_json::Value],
}

impl FieldConstraints<'_> {
    fn length_ok(&self, value: &str) -> bool {
        let length = value.chars().count() as u64;
        self.min_length.is_none_or(|min| length >= min)
            && self.max_length.is_none_or(|max| length <= max)
    }

    fn range_ok(&self, value: Decimal) -> bool {
        self.minimum.is_none_or(|min| value >= min) && self.maximum.is_none_or(|max| value <= max)
    }

    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(p) = self.pattern {
            parts.push(format!("pattern `{p}`"));
        }
        if let Some(min) = self.min_length {
            parts.push(format!("minLength {min}"));
        }
        if let Some(max) = self.max_length {
            parts.push(format!("maxLength {max}"));
        }
        if let Some(min) = self.minimum {
            parts.push(format!("minimum {min}"));
        }
        if let Some(max) = self.maximum {
            parts.push(format!("maximum {max}"));
        }
        parts.join(", ")
    }
}

/// `(create, update)` string values for a field of entity `module`.
pub fn string_samples(module: &str, c: &FieldConstraints<'_>) -> Result<(String, String), String> {
    let compiled = match c.pattern {
        Some(p) => Some({
            let translated = pattern::translate(p)?;
            let regex = regex::Regex::new(&translated.rust)
                .map_err(|e| format!("pattern `{p}` does not compile: {e}"))?;
            (translated, regex)
        }),
        None => None,
    };
    let satisfies = |value: &str| {
        c.length_ok(value)
            && compiled
                .as_ref()
                .is_none_or(|(_, regex)| regex.is_match(value))
    };

    if !c.examples.is_empty() {
        let mut values = Vec::new();
        for example in c.examples {
            let Some(text) = example.as_str() else {
                return Err(format!("example {example} is not a string"));
            };
            if !satisfies(text) {
                return Err(format!(
                    "example \"{text}\" does not satisfy {}",
                    c.describe()
                ));
            }
            values.push(text.to_string());
        }
        let create = values[0].clone();
        let update = values.get(1).cloned().unwrap_or_else(|| create.clone());
        return Ok((create, update));
    }

    match &compiled {
        Some((translated, _)) => {
            let hir = regex_syntax::Parser::new()
                .parse(&translated.rust)
                .map_err(|e| e.to_string())?;
            let create = search(&hir, 0, c, &satisfies).ok_or_else(|| {
                format!(
                    "no value satisfying {} could be generated; add an `example \"…\"` to the feature",
                    c.describe()
                )
            })?;
            let update = search(&hir, 1, c, &|v: &str| satisfies(v) && v != create)
                .unwrap_or_else(|| create.clone());
            Ok((create, update))
        }
        None => {
            let create = fit_length(&format!("contract-{module}"), c, 'x');
            let update = fit_length(&format!("contract-{module}-v2"), c, 'y');
            let update = if update == create {
                distinct_variant(&create, c).unwrap_or(update)
            } else {
                update
            };
            if !satisfies(&create) {
                return Err(format!(
                    "no value satisfying {} could be generated; add an `example \"…\"` to the feature",
                    c.describe()
                ));
            }
            Ok((create, update))
        }
    }
}

/// `(create, update)` JSON number literals for a numeric field.
pub fn numeric_samples(
    is_integer: bool,
    c: &FieldConstraints<'_>,
) -> Result<(String, String), String> {
    let render = |value: Decimal| {
        if is_integer {
            value.trunc().normalize().to_string()
        } else {
            let s = value.normalize().to_string();
            if s.contains('.') { s } else { format!("{s}.0") }
        }
    };
    if !c.examples.is_empty() {
        let mut values = Vec::new();
        for example in c.examples {
            let value = example
                .as_i64()
                .map(Decimal::from)
                .or_else(|| example.as_f64().and_then(|f| Decimal::try_from(f).ok()))
                .ok_or_else(|| format!("example {example} is not a number"))?;
            if !c.range_ok(value) {
                return Err(format!("example {value} does not satisfy {}", c.describe()));
            }
            values.push(value);
        }
        let update = values.get(1).copied().unwrap_or(values[0]);
        return Ok((render(values[0]), render(update)));
    }
    let (base_create, base_update) = if is_integer {
        (Decimal::from(42), Decimal::from(43))
    } else {
        (Decimal::new(425, 1), Decimal::new(435, 1))
    };
    let clamp = |value: Decimal| {
        let value = c.minimum.map_or(value, |min| value.max(min));
        c.maximum.map_or(value, |max| value.min(max))
    };
    let create = clamp(base_create);
    let mut update = clamp(base_update);
    if update == create {
        let step = Decimal::ONE;
        if c.range_ok(create - step) {
            update = create - step;
        } else if c.range_ok(create + step) {
            update = create + step;
        }
    }
    if is_integer && create.fract() != Decimal::ZERO {
        // Fractional bounds around a single integer: round inward.
        let inside = create.ceil();
        if !c.range_ok(inside) {
            return Err(format!("no integer satisfies {}", c.describe()));
        }
        return Ok((render(inside), render(inside)));
    }
    if !c.range_ok(create) {
        return Err(format!("no value satisfies {}", c.describe()));
    }
    Ok((render(create), render(update)))
}

/// The largest number of extra repetitions tried while reaching `minLength`.
const MAX_EXTRA: usize = 512;

fn search(
    hir: &Hir,
    variant: usize,
    c: &FieldConstraints<'_>,
    accept: &dyn Fn(&str) -> bool,
) -> Option<String> {
    for extra in 0..=MAX_EXTRA {
        let mut budget = extra;
        let mut out = String::new();
        generate(hir, variant, &mut budget, &mut out);
        if accept(&out) {
            return Some(out);
        }
        // Spare budget means no repetition can grow: more cannot help.
        if budget > 0 {
            break;
        }
        if c.max_length
            .is_some_and(|max| out.chars().count() as u64 > max)
        {
            break;
        }
    }
    None
}

fn generate(hir: &Hir, variant: usize, budget: &mut usize, out: &mut String) {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => {}
        HirKind::Literal(literal) => out.push_str(&String::from_utf8_lossy(&literal.0)),
        HirKind::Class(class) => {
            if let Some(ch) = pick_from_class(class, variant) {
                out.push(ch);
            }
        }
        HirKind::Repetition(repetition) => {
            let room = repetition
                .max
                .map_or(usize::MAX, |max| (max - repetition.min) as usize);
            let take = (*budget).min(room);
            *budget -= take;
            for _ in 0..(repetition.min as usize + take) {
                generate(&repetition.sub, variant, budget, out);
            }
        }
        HirKind::Capture(capture) => generate(&capture.sub, variant, budget, out),
        HirKind::Concat(parts) => parts.iter().for_each(|p| generate(p, variant, budget, out)),
        HirKind::Alternation(branches) => {
            let index = variant.min(branches.len() - 1);
            generate(&branches[index], variant, budget, out);
        }
    }
}

/// Readable characters first: uppercase, lowercase, digits, then the rest of
/// printable ASCII.
fn preference() -> impl Iterator<Item = char> {
    ('A'..='Z')
        .chain('a'..='z')
        .chain('0'..='9')
        .chain("-_. ".chars())
        .chain((0x21u8..=0x7E).map(char::from))
}

fn pick_from_class(class: &Class, variant: usize) -> Option<char> {
    match class {
        Class::Unicode(unicode) => {
            let contains = |ch: char| {
                unicode
                    .ranges()
                    .iter()
                    .any(|r| r.start() <= ch && ch <= r.end())
            };
            let mut readable = preference().filter(|ch| contains(*ch));
            let first = readable.next();
            let chosen = if variant > 0 {
                readable.next().or(first)
            } else {
                first
            };
            chosen.or_else(|| unicode.ranges().first().map(|r| r.start()))
        }
        Class::Bytes(bytes) => bytes
            .ranges()
            .first()
            .map(|r| char::from(r.start()))
            .filter(char::is_ascii),
    }
}

fn fit_length(base: &str, c: &FieldConstraints<'_>, pad: char) -> String {
    let mut value: String = match c.max_length {
        Some(max) => base.chars().take(max as usize).collect(),
        None => base.to_string(),
    };
    while c
        .min_length
        .is_some_and(|min| (value.chars().count() as u64) < min)
    {
        value.push(pad);
    }
    value
}

/// A same-length variant of `value` (its last character changed), when the
/// bounds truncated create and update to the same text.
fn distinct_variant(value: &str, c: &FieldConstraints<'_>) -> Option<String> {
    let mut chars: Vec<char> = value.chars().collect();
    let last = chars.last_mut()?;
    *last = if *last == '2' { '3' } else { '2' };
    let variant: String = chars.into_iter().collect();
    c.length_ok(&variant).then_some(variant)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_pattern(p: &str) -> FieldConstraints<'_> {
        FieldConstraints {
            pattern: Some(p),
            ..Default::default()
        }
    }

    fn assert_valid(c: &FieldConstraints<'_>, value: &str) {
        let re = regex::Regex::new(&pattern::translate(c.pattern.unwrap()).unwrap().rust).unwrap();
        assert!(re.is_match(value), "{value:?} must match {:?}", c.pattern);
        assert!(c.length_ok(value), "{value:?} must fit the length bounds");
    }

    #[test]
    fn generated_values_satisfy_real_world_patterns() {
        for p in [
            "^[A-Z]{2}(-[A-Z0-9]{1,3})?$",
            "^[A-Z0-9]{18}[0-9]{2}$",
            r"^\d{4}-\d{2}-\d{2}$",
            "^(GB|IE)[0-9]{2}[A-Z]{4}[0-9]{14}$",
            r"^[^@\s]+@[^@\s]+\.[a-z]{2,}$",
        ] {
            let c = with_pattern(p);
            let (create, update) = string_samples("legal_entity", &c).unwrap();
            assert_valid(&c, &create);
            assert_valid(&c, &update);
            assert_ne!(create, update, "the PUT must change the row for {p}");
        }
    }

    #[test]
    fn repetitions_grow_to_meet_min_length() {
        let c = FieldConstraints {
            pattern: Some("^[A-Z]+$"),
            min_length: Some(5),
            max_length: Some(8),
            ..Default::default()
        };
        let (create, update) = string_samples("m", &c).unwrap();
        assert_eq!(create, "AAAAA");
        assert_eq!(update, "BBBBB");
    }

    #[test]
    fn examples_win_and_are_checked() {
        let examples = [serde_json::json!("NZ-AUK"), serde_json::json!("AU")];
        let c = FieldConstraints {
            pattern: Some("^[A-Z]{2}(-[A-Z0-9]{1,3})?$"),
            examples: &examples,
            ..Default::default()
        };
        assert_eq!(
            string_samples("m", &c).unwrap(),
            ("NZ-AUK".to_string(), "AU".to_string())
        );
        let bad = [serde_json::json!("nz")];
        let c = FieldConstraints {
            examples: &bad,
            ..c
        };
        let err = string_samples("m", &c).unwrap_err();
        assert!(
            err.contains("example \"nz\" does not satisfy pattern"),
            "{err}"
        );
    }

    #[test]
    fn unpatterned_strings_fit_the_length_bounds() {
        let short = FieldConstraints {
            max_length: Some(5),
            ..Default::default()
        };
        let (create, update) = string_samples("legal_entity", &short).unwrap();
        assert_eq!(create, "contr");
        assert_ne!(create, update);
        assert!(update.chars().count() <= 5);

        let long = FieldConstraints {
            min_length: Some(30),
            ..Default::default()
        };
        let (create, _) = string_samples("m", &long).unwrap();
        assert_eq!(create.chars().count(), 30);
        assert!(create.starts_with("contract-m"));
    }

    #[test]
    fn unsatisfiable_constraints_name_the_fix() {
        let c = FieldConstraints {
            pattern: Some("^[A-Z]{2}$"),
            min_length: Some(3),
            ..Default::default()
        };
        let err = string_samples("m", &c).unwrap_err();
        assert!(err.contains("add an `example"), "{err}");
    }

    #[test]
    fn numbers_clamp_into_the_bounds() {
        let c = FieldConstraints {
            minimum: Some(Decimal::from(100)),
            ..Default::default()
        };
        assert_eq!(
            numeric_samples(true, &c).unwrap(),
            ("100".to_string(), "101".to_string())
        );
        let c = FieldConstraints {
            minimum: Some(Decimal::from(0)),
            maximum: Some(Decimal::from(1)),
            ..Default::default()
        };
        assert_eq!(
            numeric_samples(true, &c).unwrap(),
            ("1".to_string(), "0".to_string())
        );
        assert_eq!(
            numeric_samples(false, &FieldConstraints::default()).unwrap(),
            ("42.5".to_string(), "43.5".to_string())
        );
        let examples = [serde_json::json!(7)];
        let c = FieldConstraints {
            maximum: Some(Decimal::from(5)),
            examples: &examples,
            ..Default::default()
        };
        assert!(numeric_samples(true, &c).is_err());
    }
}
