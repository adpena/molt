//! CPython's argument refusals and its name suggestions (v3.13.16 Python/suggestions.c).
//! Work is bounded by the candidate limit and the trimmed UTF-8 byte lengths.

pub const MAX_CANDIDATE_ITEMS: usize = 750;
const MAX_STRING_SIZE: usize = 40;
const MOVE_COST: usize = 2;

fn substitution_cost(a: u8, b: u8) -> usize {
    if a == b {
        0
    } else if a.eq_ignore_ascii_case(&b) {
        1
    } else {
        MOVE_COST
    }
}

fn edit_cost<'a>(mut a: &'a [u8], mut b: &'a [u8], max_cost: usize) -> usize {
    while !a.is_empty() && !b.is_empty() && a[0] == b[0] {
        a = &a[1..];
        b = &b[1..];
    }
    while !a.is_empty() && !b.is_empty() && a.last() == b.last() {
        a = &a[..a.len() - 1];
        b = &b[..b.len() - 1];
    }
    if a.is_empty() || b.is_empty() {
        return (a.len() + b.len()) * MOVE_COST;
    }
    if a.len() > MAX_STRING_SIZE || b.len() > MAX_STRING_SIZE {
        return max_cost + 1;
    }
    if b.len() < a.len() {
        std::mem::swap(&mut a, &mut b);
    }
    if (b.len() - a.len()) * MOVE_COST > max_cost {
        return max_cost + 1;
    }
    let mut row = [0usize; MAX_STRING_SIZE];
    for (index, slot) in row[..a.len()].iter_mut().enumerate() {
        *slot = (index + 1) * MOVE_COST;
    }
    let mut result = 0;
    for (b_index, &code) in b.iter().enumerate() {
        let mut distance = b_index * MOVE_COST;
        result = distance;
        let mut minimum = usize::MAX;
        for (index, &other) in a.iter().enumerate() {
            let substitute = distance + substitution_cost(code, other);
            distance = row[index];
            result = (result.min(distance) + MOVE_COST).min(substitute);
            row[index] = result;
            minimum = minimum.min(result);
        }
        if minimum > max_cost {
            return max_cost + 1;
        }
    }
    result
}

pub fn calculate_suggestion<'a>(name: &str, candidates: &[&'a str]) -> Option<&'a str> {
    if candidates.len() >= MAX_CANDIDATE_ITEMS {
        return None;
    }
    let mut best_distance = usize::MAX;
    let mut best = None;
    for &candidate in candidates {
        if candidate == name {
            continue;
        }
        let max_distance =
            ((name.len() + candidate.len() + 3) * MOVE_COST / 6).min(best_distance - 1);
        let distance = edit_cost(name.as_bytes(), candidate.as_bytes(), max_distance);
        if distance <= max_distance {
            best = Some(candidate);
            best_distance = distance;
        }
    }
    best
}

/// The refusal texts of `Python/getargs.c`, 3.12 through 3.15. The runtime's
/// native binder and the C-API argument parsers raise the same ones.
#[derive(Clone, Copy)]
pub struct ArgumentDiagnostics<'a> {
    /// The name after `:` in the format, or the parser's `fname`.
    pub function: Option<&'a str>,
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// The bound that `given` breaks. No word: one count is allowed.
fn broken_bound(required: usize, limit: usize, given: usize) -> (Option<&'static str>, usize) {
    match given < required {
        _ if required == limit => (None, limit),
        true => (Some("at least"), required),
        false => (Some("at most"), limit),
    }
}

impl<'a> ArgumentDiagnostics<'a> {
    pub fn named(function: &'a str) -> Self {
        Self {
            function: Some(function),
        }
    }

    fn subject(&self, unnamed: &str) -> String {
        match self.function {
            Some(function) => format!("{function}()"),
            None => unnamed.to_owned(),
        }
    }

    /// A count check without a format, `_PyArg_CheckPositional` and
    /// `PyArg_UnpackTuple`. It names the bare function.
    pub fn positional_range(&self, required: usize, limit: usize, given: usize) -> String {
        let (bound, count) = broken_bound(required, limit, given);
        let bound = match bound {
            Some(bound) => format!("{bound} "),
            None => String::new(),
        };
        let plural = plural(count);
        match self.function {
            Some(function) => {
                format!("{function} expected {bound}{count} argument{plural}, got {given}")
            }
            None => format!(
                "unpacked tuple should have {bound}{count} element{plural}, but has {given}"
            ),
        }
    }

    /// A tuple parse without keywords.
    pub fn argument_count(&self, required: usize, limit: usize, given: usize) -> String {
        let (bound, count) = broken_bound(required, limit, given);
        let bound = bound.unwrap_or("exactly");
        let subject = self.subject("function");
        format!(
            "{subject} takes {bound} {count} argument{} ({given} given)",
            plural(count)
        )
    }

    /// `given` counts keywords. `positional` is the number of the others.
    pub fn too_many(&self, limit: usize, positional: usize, given: usize) -> String {
        format!(
            "{} takes at most {limit} {}argument{} ({given} given)",
            self.subject("function"),
            if positional == 0 { "keyword " } else { "" },
            plural(limit),
        )
    }

    pub fn positional_count(&self, bound: &str, count: usize, given: usize) -> String {
        let subject = self.subject("function");
        if count == 0 {
            return format!("{subject} takes no positional arguments");
        }
        format!(
            "{subject} takes {bound} {count} positional argument{} ({given} given)",
            plural(count)
        )
    }

    /// `position` starts at 1.
    pub fn missing(&self, name: &str, position: usize) -> String {
        format!(
            "{} missing required argument '{name}' (pos {position})",
            self.subject("function")
        )
    }

    pub fn given_twice(&self, name: &str, position: usize) -> String {
        format!(
            "argument for {} given by name ('{name}') and position ({position})",
            self.subject("function")
        )
    }

    /// The texts before and after the keyword's own `str`. `hint` is `None` for
    /// a target before 3.13, which does not suggest a name.
    pub fn unexpected_keyword(&self, hint: Option<Option<&str>>) -> (String, String) {
        let subject = self.subject("this function");
        match hint {
            None => (
                "'".to_owned(),
                format!("' is an invalid keyword argument for {subject}"),
            ),
            Some(suggestion) => (
                format!("{subject} got an unexpected keyword argument '"),
                match suggestion {
                    Some(name) => format!("'. Did you mean '{name}'?"),
                    None => "'".to_owned(),
                },
            ),
        }
    }

    /// `cfunction_check_kwargs`: no parameter has a keyword. `callable` is the
    /// text of `_PyObject_FunctionStr`, with the module. It is bytes because a
    /// name can hold surrogates.
    pub fn no_keywords(callable: &[u8]) -> Vec<u8> {
        [callable, b"() takes no keyword arguments"].concat()
    }

    pub fn invalid_keyword(&self) -> String {
        format!(
            "invalid keyword argument for {}",
            self.subject("this function")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_obey_utf8_costs_ties_affixes_and_candidate_cap() {
        assert_eq!(edit_cost("é".as_bytes(), b"e", 4), 4);
        assert_eq!(calculate_suggestion("abd", &["abc", "abe"]), Some("abc"));
        assert_eq!(
            calculate_suggestion("abc", &["abc", "abd", "abC"]),
            Some("abC")
        );
        assert_eq!(calculate_suggestion("abcdef", &["ghijkl"]), None);
        assert_eq!(
            calculate_suggestion("ordr", &["order"; MAX_CANDIDATE_ITEMS]),
            None
        );
        assert_eq!(edit_cost(&[b'a'; 41], &[b'b'; 41], 100), 101);
        let prefix = "x".repeat(60);
        assert_eq!(
            edit_cost(
                format!("{prefix}a").as_bytes(),
                format!("{prefix}b").as_bytes(),
                2
            ),
            2
        );
    }
}
