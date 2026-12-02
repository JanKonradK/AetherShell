//! Safe inline calculator: arithmetic, functions, bases, percentages and unit conversion.

use aether_types::CalcResult;

/// Evaluates `input` when it clearly looks like math or a conversion; `None` otherwise.
pub fn evaluate(input: &str) -> Option<CalcResult> {
    let trimmed = input.trim().trim_start_matches('=').trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(result) = percent_of(&lower).or_else(|| convert_units(&lower)) {
        return Some(result);
    }
    if !looks_like_expression(&lower) {
        return None;
    }
    let value = Parser::new(&lower).parse()?;
    Some(number_result(trimmed, value))
}

/// Requires at least a digit or constant plus an operator/function, or a base literal.
fn looks_like_expression(s: &str) -> bool {
    if s.starts_with("0x") || s.starts_with("0b") {
        return true;
    }
    let has_digit = s.chars().any(|c| c.is_ascii_digit());
    let has_operator = s.chars().any(|c| "+-*/^%()".contains(c));
    let has_function = FUNCTIONS.iter().any(|f| s.contains(&format!("{f}(")));
    let only_constant = matches!(s, "pi" | "e");
    (has_digit && (has_operator || has_function)) || has_function || only_constant
}

const FUNCTIONS: &[&str] = &["sqrt", "sin", "cos", "tan", "log", "ln", "abs", "round", "floor", "ceil"];

/// Formats a numeric result, adding a hex hint for non-trivial integers.
fn number_result(expression: &str, value: f64) -> CalcResult {
    let copy_value = format_number(value);
    let mut display = copy_value.clone();
    if value.fract() == 0.0 && value.abs() >= 16.0 && value.abs() < 1e15 {
        let int = value as i64;
        let hex = if int < 0 { format!("-0x{:X}", -int) } else { format!("0x{int:X}") };
        display = format!("{display}  ({hex})");
    }
    CalcResult { expression: expression.to_string(), display, copy_value }
}

/// Renders a float without trailing noise (up to 10 decimal places).
fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    let s = format!("{value:.10}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Handles `"<p>% of <n>"`.
fn percent_of(s: &str) -> Option<CalcResult> {
    let (left, right) = s.split_once(" of ")?;
    let pct: f64 = left.trim().strip_suffix('%')?.trim().parse().ok()?;
    let base = Parser::new(right.trim()).parse()?;
    Some(number_result(s, pct / 100.0 * base))
}

/// Handles `"<val> <from> to|in <to>"` for supported unit pairs.
fn convert_units(s: &str) -> Option<CalcResult> {
    let (left, to) = s.split_once(" to ").or_else(|| s.split_once(" in "))?;
    let to = to.trim();
    let left = left.trim();
    let split = left.find(|c: char| c.is_ascii_alphabetic())?;
    let value: f64 = left[..split].trim().parse().ok()?;
    let from = left[split..].trim();
    let out = convert(value, from, to)?;
    let copy_value = format_number(round_to(out, 4));
    Some(CalcResult {
        expression: s.to_string(),
        display: format!("{copy_value} {to}"),
        copy_value,
    })
}

fn round_to(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (v * f).round() / f
}

/// Converts between units of the same dimension.
fn convert(value: f64, from: &str, to: &str) -> Option<f64> {
    if let (Some(a), Some(b)) = (temp_kind(from), temp_kind(to)) {
        let celsius = if a { value } else { (value - 32.0) * 5.0 / 9.0 };
        return Some(if b { celsius } else { celsius * 9.0 / 5.0 + 32.0 });
    }
    let (dim_a, fa) = linear_factor(from)?;
    let (dim_b, fb) = linear_factor(to)?;
    (dim_a == dim_b).then(|| value * fa / fb)
}

/// `Some(true)` for Celsius, `Some(false)` for Fahrenheit.
fn temp_kind(unit: &str) -> Option<bool> {
    match unit {
        "c" | "°c" | "celsius" => Some(true),
        "f" | "°f" | "fahrenheit" => Some(false),
        _ => None,
    }
}

/// Dimension id and factor to the base unit (metres, kilograms, bytes).
fn linear_factor(unit: &str) -> Option<(u8, f64)> {
    Some(match unit {
        "km" => (0, 1000.0),
        "m" => (0, 1.0),
        "cm" => (0, 0.01),
        "mi" | "mile" | "miles" => (0, 1609.344),
        "ft" | "feet" => (0, 0.3048),
        "in" | "inch" | "inches" => (0, 0.0254),
        "kg" => (1, 1.0),
        "lb" | "lbs" => (1, 0.453_592_37),
        "kb" => (2, 1024.0),
        "mb" => (2, 1024f64.powi(2)),
        "gb" => (2, 1024f64.powi(3)),
        "tb" => (2, 1024f64.powi(4)),
        _ => return None,
    })
}

/// Recursive-descent parser over a byte slice.
struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src: src.as_bytes(), pos: 0 }
    }

    /// Parses the full input, failing on trailing garbage or non-finite results.
    fn parse(mut self) -> Option<f64> {
        let v = self.expr()?;
        self.skip_ws();
        (self.pos == self.src.len() && v.is_finite()).then_some(v)
    }

    fn skip_ws(&mut self) {
        while self.src.get(self.pos).is_some_and(|c| c.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.skip_ws();
        if self.src.get(self.pos) == Some(&c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// expr := term (('+'|'-') term)*
    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        loop {
            if self.eat(b'+') {
                v += self.term()?;
            } else if self.eat(b'-') {
                v -= self.term()?;
            } else {
                return Some(v);
            }
        }
    }

    /// term := unary (('*'|'/'|'%') unary)*
    fn term(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        loop {
            if self.eat(b'*') {
                v *= self.unary()?;
            } else if self.eat(b'/') {
                let d = self.unary()?;
                if d == 0.0 {
                    return None;
                }
                v /= d;
            } else if self.eat(b'%') {
                let d = self.unary()?;
                if d == 0.0 {
                    return None;
                }
                v %= d;
            } else {
                return Some(v);
            }
        }
    }

    /// unary := ('-'|'+') unary | power
    fn unary(&mut self) -> Option<f64> {
        if self.eat(b'-') {
            return Some(-self.unary()?);
        }
        if self.eat(b'+') {
            return self.unary();
        }
        self.power()
    }

    /// power := atom ('^' unary)?   (right-associative)
    fn power(&mut self) -> Option<f64> {
        let base = self.atom()?;
        if self.eat(b'^') {
            return Some(base.powf(self.unary()?));
        }
        Some(base)
    }

    /// atom := number | ident ['(' expr ')'] | '(' expr ')'
    fn atom(&mut self) -> Option<f64> {
        self.skip_ws();
        if self.eat(b'(') {
            let v = self.expr()?;
            return self.eat(b')').then_some(v);
        }
        let c = *self.src.get(self.pos)?;
        if c.is_ascii_digit() || c == b'.' {
            return self.number();
        }
        if c.is_ascii_alphabetic() {
            return self.ident();
        }
        None
    }

    fn number(&mut self) -> Option<f64> {
        let rest = &self.src[self.pos..];
        for (prefix, radix) in [(b"0x", 16), (b"0b", 2)] {
            if rest.starts_with(prefix) {
                let digits = rest[2..].iter().take_while(|c| c.is_ascii_alphanumeric()).count();
                let text = std::str::from_utf8(&rest[2..2 + digits]).ok()?;
                self.pos += 2 + digits;
                return i64::from_str_radix(text, radix).ok().map(|v| v as f64);
            }
        }
        let len = rest.iter().take_while(|c| c.is_ascii_digit() || **c == b'.').count();
        self.pos += len;
        std::str::from_utf8(&rest[..len]).ok()?.parse().ok()
    }

    fn ident(&mut self) -> Option<f64> {
        let start = self.pos;
        while self.src.get(self.pos).is_some_and(|c| c.is_ascii_alphabetic()) {
            self.pos += 1;
        }
        let name = std::str::from_utf8(&self.src[start..self.pos]).ok()?;
        match name {
            "pi" => return Some(std::f64::consts::PI),
            "e" => return Some(std::f64::consts::E),
            _ => {}
        }
        if !self.eat(b'(') {
            return None;
        }
        let arg = self.expr()?;
        if !self.eat(b')') {
            return None;
        }
        Some(match name {
            "sqrt" if arg >= 0.0 => arg.sqrt(),
            "sin" => arg.sin(),
            "cos" => arg.cos(),
            "tan" => arg.tan(),
            "log" if arg > 0.0 => arg.log10(),
            "ln" if arg > 0.0 => arg.ln(),
            "abs" => arg.abs(),
            "round" => arg.round(),
            "floor" => arg.floor(),
            "ceil" => arg.ceil(),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::evaluate;

    fn val(s: &str) -> String {
        evaluate(s).expect(s).copy_value
    }

    #[test]
    fn arithmetic_and_precedence() {
        assert_eq!(val("2+3*4"), "14");
        assert_eq!(val("(2+3)*4"), "20");
        assert_eq!(val("2^3^2"), "512");
        assert_eq!(val("-2^2"), "-4");
        assert_eq!(val("10 % 3"), "1");
        assert_eq!(val("7/2"), "3.5");
    }

    #[test]
    fn functions_and_constants() {
        assert_eq!(val("sqrt(16)"), "4");
        assert_eq!(val("log(1000)"), "3");
        assert_eq!(val("floor(2.7)+ceil(1.1)"), "4");
        assert!(val("pi").starts_with("3.14159"));
    }

    #[test]
    fn bases_and_hex_hint() {
        assert_eq!(val("0xFF"), "255");
        assert_eq!(val("0b1010 + 1"), "11");
        assert!(evaluate("200+55").unwrap().display.contains("0xFF"));
    }

    #[test]
    fn percent_and_units() {
        assert_eq!(val("15% of 240"), "36");
        assert_eq!(val("1 km to m"), "1000");
        assert_eq!(val("100 c to f"), "212");
        assert_eq!(val("1 gb in mb"), "1024");
        assert_eq!(val("10 kg to lb"), "22.0462");
        assert!(evaluate("1 kg to km").is_none());
    }

    #[test]
    fn rejects_non_math() {
        for s in ["steam", "", "discord", "1/0", "sqrt(-1)", "chrome 2"] {
            assert!(evaluate(s).is_none(), "{s}");
        }
    }
}
