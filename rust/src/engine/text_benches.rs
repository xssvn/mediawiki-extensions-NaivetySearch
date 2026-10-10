use super::*;
use std::hint::black_box;
use std::time::{Duration, Instant};

fn baseline_normalize(text: &str) -> String {
    const STOP_WORDS: &[&str] = &["and", "or", "at", "the", "a", "an", "of", "to", "in", "on"];
    let mut normalized = String::with_capacity(text.len());
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, '&' | '\u{FF06}')) {
        if word.is_empty() || STOP_WORDS.iter().any(|s| word.eq_ignore_ascii_case(s)) {
            continue;
        }
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    normalized
}

fn baseline_fold(analyzer: &mut TextAnalyzer, text: &str) -> String {
    let norm = baseline_normalize(text);
    let mut stream = analyzer.token_stream(&norm);
    if stream.advance() {
        stream.token().text.clone()
    } else {
        String::new()
    }
}

fn fold_analyzer() -> TextAnalyzer {
    let index = Index::create_in_ram(build_schema());
    register_tokenizers(&index);
    folder(&index)
}

fn assert_matches_baseline(before: &mut TextAnalyzer, after: &mut TextAnalyzer, text: &str) {
    assert_eq!(normalize_exact(text), baseline_normalize(text), "{text:?}");
    assert_eq!(
        fold_text(after, text),
        baseline_fold(before, text),
        "{text:?}"
    );
}

#[test]
fn folding_preserves_exact_outputs() {
    let cases = [
        ("", "", ""),
        (" THE & a AND or at an of to in on ＆ ", "", ""),
        ("  THE Hunt at Dawn  ", "Hunt Dawn", "hunt dawn"),
        ("AT&T", "T", "t"),
        ("IT Help Desk", "IT Help Desk", "it help desk"),
        ("A Café", "Café", "cafe"),
        (
            "Pokémon ＆ Café\u{a0}Map",
            "Pokémon Café Map",
            "pokemon cafe map",
        ),
        ("ＣＡＦÉ Ａ ＴＨＥ", "ＣＡＦÉ Ａ ＴＨＥ", "cafe a the"),
        ("Á ſ K", "Á ſ K", "a s k"),
        ("ΟΣ İ", "ΟΣ İ", "οσ i\u{307}"),
        (
            "Cafe\u{301} 東京 🦀",
            "Cafe\u{301} 東京 🦀",
            "cafe\u{301} 東京 🦀",
        ),
        (
            "A,B! C++ [THE] a_b /X:2?",
            "A,B! C++ [THE] a_b /X:2?",
            "a,b! c++ [the] a_b /x:2?",
        ),
        (
            "\0ABC\x01\x1f\x7f",
            "\0ABC\x01\x1f\x7f",
            "\0abc\x01\x1f\x7f",
        ),
        (
            "\x0bScout\x0bTHE\x0bTower\x0b",
            "Scout Tower",
            "scout tower",
        ),
        ("Scout＆Tower", "Scout Tower", "scout tower"),
    ];
    let mut before = fold_analyzer();
    let mut after = before.clone();
    for _ in 0..2 {
        for (text, normalized, folded) in cases {
            assert_eq!(normalize_exact(text), normalized, "{text:?}");
            assert_eq!(fold_text(&mut after, text), folded, "{text:?}");
            assert_matches_baseline(&mut before, &mut after, text);
        }
    }
    for separator in [
        '\t', '\n', '\x0b', '\x0c', '\r', ' ', '\u{85}', '\u{a0}', '\u{1680}', '\u{2000}',
        '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}',
        '\u{2008}', '\u{2009}', '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}',
        '\u{3000}', '&', '＆',
    ] {
        let text = format!("{separator}Scout{separator}THE{separator}Café{separator}");
        assert_eq!(normalize_exact(&text), "Scout Café", "{text:?}");
        assert_eq!(fold_text(&mut after, &text), "scout cafe", "{text:?}");
        assert_matches_baseline(&mut before, &mut after, &text);
    }
}

#[test]
fn folding_matches_all_ascii_bytes() {
    let mut before = fold_analyzer();
    let mut after = before.clone();
    for byte in 0..=127_u8 {
        let c = char::from(byte);
        let text = format!("LEFT{c}RIGHT");
        let normalized = if matches!(byte, b'\t'..=b'\r' | b' ' | b'&') {
            "LEFT RIGHT".to_string()
        } else {
            text.clone()
        };
        assert_eq!(normalize_exact(&text), normalized, "byte={byte}");
        assert_eq!(
            fold_text(&mut after, &text),
            normalized.to_ascii_lowercase(),
            "byte={byte}"
        );
        assert_matches_baseline(&mut before, &mut after, &text);
        assert_matches_baseline(&mut before, &mut after, &c.to_string());
        for right in 0..=127_u8 {
            assert_matches_baseline(
                &mut before,
                &mut after,
                &format!("X{c}{}{c}Y", char::from(right)),
            );
        }
    }
    let ascii: String = (0..=127_u8).map(char::from).collect();
    assert_matches_baseline(&mut before, &mut after, &ascii.repeat(4));
    for len in [0, 1, 7, 8, 15, 16, 31, 32, 63, 64, 65, 127, 128, 129, 255] {
        let text = "Z".repeat(len);
        assert_eq!(fold_text(&mut after, &text), "z".repeat(len));
        assert_matches_baseline(&mut before, &mut after, &text);
        assert_matches_baseline(&mut before, &mut after, &format!("{text}É"));
    }
}

fn elapsed(iterations: usize, run: &mut impl FnMut()) -> f64 {
    let start = Instant::now();
    for _ in 0..iterations {
        run();
    }
    start.elapsed().as_secs_f64()
}

fn measure_pair(name: &str, strings: usize, mut before: impl FnMut(), mut after: impl FnMut()) {
    let warmup = Instant::now();
    let mut iterations = 0;
    while warmup.elapsed() < Duration::from_millis(100) {
        before();
        after();
        iterations += 1;
    }
    let mut old = [0.0_f64; 9];
    let mut new = [0.0_f64; 9];
    let mut gain = [0.0_f64; 9];
    for i in 0..old.len() {
        let (b, a) = if i % 2 == 0 {
            (
                elapsed(iterations, &mut before),
                elapsed(iterations, &mut after),
            )
        } else {
            let a = elapsed(iterations, &mut after);
            (elapsed(iterations, &mut before), a)
        };
        old[i] = b * 1e9 / (iterations * strings) as f64;
        new[i] = a * 1e9 / (iterations * strings) as f64;
        gain[i] = (1.0 - a / b) * 100.0;
    }
    old.sort_by(f64::total_cmp);
    new.sort_by(f64::total_cmp);
    gain.sort_by(f64::total_cmp);
    println!(
        "{name:24} before {:8.1} after {:8.1} ns/string; paired gain {:6.1}% ({:.1}..{:.1}%), n={iterations}",
        old[4], new[4], gain[4], gain[0], gain[8],
    );
}

#[test]
#[ignore = "paired local benchmark; run with --release --ignored --nocapture --test-threads=1"]
fn text_performance() {
    if cfg!(debug_assertions) {
        panic!("benchmarks require --release");
    }
    let long = "Golden MINIGUNNER: Strategy, Upgrades & Abilities ".repeat(16);
    let ascii = [
        "Golden Minigunner",
        "Sun & Moon Crate",
        "  THE Hunt at Dawn  ",
        "IT Help Desk",
        "A,B! C++ [THE] a_b /X:2?",
        "\x0bScout\x0bTower\0",
    ];
    let unicode = [
        "Pokémon ＆ Café\u{a0}Map",
        "ＣＡＦÉ Ａ ＴＨＥ",
        "ΟΣ İ",
        "Cafe\u{301} 東京 🦀",
        "Straße Æsir Łódź",
        "Café\u{2003}THE\u{3000}Map",
    ];
    let mixed: Vec<_> = ascii
        .into_iter()
        .zip(unicode)
        .flat_map(|(a, u)| [a, u])
        .collect();
    for (name, texts) in [
        ("short", &["Scout", "SCOUT", "scout", "IT", "X"] as &[&str]),
        ("ascii", ascii.as_slice()),
        ("long-ascii", &[long.as_str()]),
        ("removed", &["", "THE", "and & of ＆ a", " \t\x0b\x0c\r\n "]),
        ("unicode", unicode.as_slice()),
        ("mixed", mixed.as_slice()),
    ] {
        let mut before = fold_analyzer();
        let mut after = before.clone();
        for text in texts {
            assert_matches_baseline(&mut before, &mut after, text);
        }
        measure_pair(
            &format!("normalize/{name}"),
            texts.len(),
            || {
                for text in black_box(texts) {
                    black_box(baseline_normalize(black_box(text)));
                }
            },
            || {
                for text in black_box(texts) {
                    black_box(normalize_exact(black_box(text)));
                }
            },
        );
        measure_pair(
            &format!("fold/{name}"),
            texts.len(),
            || {
                for text in black_box(texts) {
                    black_box(baseline_fold(&mut before, black_box(text)));
                }
            },
            || {
                for text in black_box(texts) {
                    black_box(fold_text(&mut after, black_box(text)));
                }
            },
        );
    }
}
