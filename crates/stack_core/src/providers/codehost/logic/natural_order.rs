//! The order a person expects names in: runs of digits compare as numbers
//! (`v2.10.0` after `v2.9.0`), letters ignore case.

use std::cmp::Ordering;
use std::iter::Peekable;
use std::str::Chars;

pub(crate) fn compare(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let order = match (left.peek(), right.peek()) {
            (None, None) => break,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, y) = (digits(&mut left), digits(&mut right));
                // Without leading zeros, the longer number is the larger one.
                x.len().cmp(&y.len()).then_with(|| x.cmp(&y))
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                left.next();
                right.next();
                order
            }
        };
        if order.is_ne() {
            return order;
        }
    }
    // Equal to a person: keep the order total.
    a.cmp(b)
}

/// The number `chars` is at, without its leading zeros.
fn digits(chars: &mut Peekable<Chars<'_>>) -> String {
    let mut number = String::new();
    while let Some(digit) = chars.next_if(char::is_ascii_digit) {
        if !(number.is_empty() && digit == '0') {
            number.push(digit);
        }
    }
    number
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_compare_as_numbers_and_letters_ignore_case() {
        for (smaller, larger) in [
            ("v2.9.0", "v2.10.0"),
            ("file2", "file10"),
            ("alpha", "Beta"),
            ("a", "ab"),
            ("rc.2", "rc.10"),
            ("1", "a"),
            ("v9", "v99999999999999999999999"),
        ] {
            assert_eq!(compare(smaller, larger), Ordering::Less, "{smaller}");
            assert_eq!(compare(larger, smaller), Ordering::Greater, "{smaller}");
        }
        assert_eq!(compare("a1", "a1"), Ordering::Equal);
        // Equal numbers and letters: still a total order.
        assert_ne!(compare("v01", "v1"), Ordering::Equal);
        assert_ne!(compare("README", "readme"), Ordering::Equal);
    }
}
