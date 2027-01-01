//! Texto: prévia de uma linha e reparo de mojibake (`textutil.py`).

/// `textwrap.shorten` do Python: corta em fronteira de palavra ou de hífen.
fn shorten(text: &str, width: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let joined = words.join(" ");
    if joined.chars().count() <= width {
        return joined;
    }
    // Uma vaga é da reticência.
    let mut end = 0;
    let mut used = 0;
    let mut start = 0;
    for word in words {
        let gap = usize::from(start > 0);
        let mut offset = 0;
        for piece in split_hyphens(word) {
            let length = piece.chars().count();
            let gap = if offset == 0 { gap } else { 0 };
            if used + gap + length + 1 > width {
                if length > width {
                    // Pedaço maior que a linha: aproveita até o último hífen que couber.
                    let room = width - used - gap;
                    let fits: String = piece.chars().take(room).collect();
                    if let Some(hyphen) = fits.rfind('-')
                        && fits[..hyphen].contains(|c| c != '-')
                        && fits[..=hyphen].chars().count() < room
                    {
                        end = start + offset + hyphen + 1;
                    }
                }
                return format!("{}…", &joined[..end]);
            }
            used += gap + length;
            offset += piece.len();
            end = start + offset;
        }
        start += word.len() + 1;
    }
    format!("{}…", &joined[..end])
}

/// Pontos em que o `TextWrapper` aceita quebrar dentro de uma palavra.
fn split_hyphens(word: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = word.char_indices().collect();
    let at = |i: isize| {
        usize::try_from(i)
            .ok()
            .and_then(|i| chars.get(i))
            .map(|c| c.1)
    };
    let letter =
        |i: isize| at(i).is_some_and(|c| c == '_' || (c.is_alphanumeric() && !c.is_numeric()));
    let word_char = |i: isize| at(i).is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut cuts = vec![];
    let mut i = 0isize;
    while let Some(c) = at(i) {
        if c != '-' {
            i += 1;
            continue;
        }
        let mut run = i;
        while at(run) == Some('-') {
            run += 1;
        }
        let before = word_char(i - 1) || at(i - 1).is_some_and(|c| "!\"'&.,?".contains(c));
        if run - i >= 2 && before && word_char(run) {
            // Travessão digitado como `--`: quebra dos dois lados.
            cuts.extend([i, run]);
        } else if run - i == 1 {
            let left = (letter(i - 1) && letter(i - 2))
                || (letter(i - 1) && at(i - 2) == Some('-') && letter(i - 3));
            let right =
                letter(i + 1) && (letter(i + 2) || (at(i + 2) == Some('-') && letter(i + 3)));
            if left && right {
                cuts.push(run);
            }
        }
        i = run;
    }
    let mut pieces = vec![];
    let mut from = 0;
    for cut in cuts {
        let to = chars[cut as usize].0;
        pieces.push(&word[from..to]);
        from = to;
    }
    pieces.push(&word[from..]);
    pieces
}

/// Prévia do pedido em uma linha, como em `task list`.
pub fn task_preview(prompt: &str) -> String {
    let short = shorten(prompt, 72);
    match short.strip_suffix('…') {
        Some(body) => format!("{}…", body.trim_end_matches(['.', ',', ';', ':'])),
        None => short,
    }
}

/// Desfaz UTF-8 lido como CP1252 ("exigÃªncia"), comum em terminal Windows
/// (bug-049). Devolve o original quando não for o caso.
pub fn repair_mojibake(text: &str) -> String {
    let markers = |s: &str| s.chars().filter(|c| matches!(c, 'Ã' | 'Â')).count();
    let mut current = text.to_owned();
    // Mojibake duplo existe; triplo é teórico.
    for _ in 0..2 {
        let suspicious = current
            .chars()
            .zip(current.chars().skip(1))
            .any(|(a, b)| matches!(a, 'Ã' | 'Â') && ('\u{a0}'..='\u{bf}').contains(&b));
        if !suspicious {
            break;
        }
        let bytes: Option<Vec<u8>> = current.chars().map(cp1252_byte).collect();
        match bytes.and_then(|b| String::from_utf8(b).ok()) {
            Some(fixed) if markers(&fixed) < markers(&current) => current = fixed,
            _ => break,
        }
    }
    current
}

fn cp1252_byte(c: char) -> Option<u8> {
    const HIGH: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    match c as u32 {
        code @ (0..=0x7f | 0xa0..=0xff) => Some(code as u8),
        // Posições sem caractere no CP1252: o codec do Python também recusa.
        0x80..=0x9f => None,
        _ => HIGH.chars().position(|h| h == c).map(|i| 0x80 + i as u8),
    }
}
