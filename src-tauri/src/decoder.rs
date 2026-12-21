//! Morse pattern ("." and "-") to text. Pure logic, no platform code.

#[derive(Debug, PartialEq)]
pub enum Decoded {
    Char(&'static str),
    /// Eight dits: the CW error signal, treated as "delete previous character".
    Backspace,
    Unknown,
}

pub const TABLE: &[(&str, &str)] = &[
    (".-", "a"), ("-...", "b"), ("-.-.", "c"), ("-..", "d"), (".", "e"),
    ("..-.", "f"), ("--.", "g"), ("....", "h"), ("..", "i"), (".---", "j"),
    ("-.-", "k"), (".-..", "l"), ("--", "m"), ("-.", "n"), ("---", "o"),
    (".--.", "p"), ("--.-", "q"), (".-.", "r"), ("...", "s"), ("-", "t"),
    ("..-", "u"), ("...-", "v"), (".--", "w"), ("-..-", "x"), ("-.--", "y"),
    ("--..", "z"),
    (".----", "1"), ("..---", "2"), ("...--", "3"), ("....-", "4"), (".....", "5"),
    ("-....", "6"), ("--...", "7"), ("---..", "8"), ("----.", "9"), ("-----", "0"),
    (".-.-.-", "."), ("--..--", ","), ("..--..", "?"), (".----.", "'"),
    ("-.-.--", "!"), ("-..-.", "/"), ("-.--.", "("), ("-.--.-", ")"),
    (".-...", "&"), ("---...", ":"), ("-.-.-.", ";"), ("-...-", "="),
    (".-.-.", "+"), ("-....-", "-"), ("..--.-", "_"), (".-..-.", "\""),
    ("...-..-", "$"), (".--.-.", "@"),
];

pub fn decode(pattern: &str) -> Decoded {
    if pattern == "........" {
        return Decoded::Backspace;
    }
    TABLE
        .iter()
        .find(|(p, _)| *p == pattern)
        .map_or(Decoded::Unknown, |(_, c)| Decoded::Char(c))
}

/// Straight key: a press shorter than two dit lengths is a dit.
pub fn classify(press_ms: f64, dit_ms: f64) -> char {
    if press_ms < 2.0 * dit_ms { '.' } else { '-' }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn letters_and_digits() {
        assert_eq!(decode(".-"), Decoded::Char("a"));
        assert_eq!(decode("--.-"), Decoded::Char("q"));
        assert_eq!(decode("--.."), Decoded::Char("z"));
        assert_eq!(decode("-----"), Decoded::Char("0"));
        assert_eq!(decode("..--.."), Decoded::Char("?"));
    }

    #[test]
    fn covers_alphabet_and_digits() {
        let have: HashSet<&str> = TABLE.iter().map(|(_, c)| *c).collect();
        for c in "abcdefghijklmnopqrstuvwxyz0123456789".chars() {
            assert!(have.contains(c.to_string().as_str()), "missing {c}");
        }
    }

    #[test]
    fn no_duplicates() {
        let patterns: HashSet<&str> = TABLE.iter().map(|(p, _)| *p).collect();
        let chars: HashSet<&str> = TABLE.iter().map(|(_, c)| *c).collect();
        assert_eq!(patterns.len(), TABLE.len());
        assert_eq!(chars.len(), TABLE.len());
    }

    #[test]
    fn error_and_unknown() {
        assert_eq!(decode("........"), Decoded::Backspace);
        assert_eq!(decode("......."), Decoded::Unknown);
        assert_eq!(decode(""), Decoded::Unknown);
    }

    #[test]
    fn straight_key_boundaries() {
        assert_eq!(classify(199.0, 100.0), '.');
        assert_eq!(classify(200.0, 100.0), '-');
        assert_eq!(classify(201.0, 100.0), '-');
    }
}
