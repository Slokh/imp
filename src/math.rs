//! Writes the LaTeX models put in replies as plain characters, since Discord shows it raw.

/// Longest formula rewritten; two dollar signs further apart are more likely prices.
const LONGEST: usize = 300;

const WORDS: &[(&str, &str)] = &[
    ("alpha", "α"),
    ("beta", "β"),
    ("gamma", "γ"),
    ("delta", "δ"),
    ("epsilon", "ε"),
    ("varepsilon", "ε"),
    ("zeta", "ζ"),
    ("eta", "η"),
    ("theta", "θ"),
    ("kappa", "κ"),
    ("lambda", "λ"),
    ("mu", "μ"),
    ("nu", "ν"),
    ("xi", "ξ"),
    ("pi", "π"),
    ("rho", "ρ"),
    ("sigma", "σ"),
    ("tau", "τ"),
    ("phi", "φ"),
    ("varphi", "φ"),
    ("chi", "χ"),
    ("psi", "ψ"),
    ("omega", "ω"),
    ("Gamma", "Γ"),
    ("Delta", "Δ"),
    ("Theta", "Θ"),
    ("Lambda", "Λ"),
    ("Pi", "Π"),
    ("Sigma", "Σ"),
    ("Phi", "Φ"),
    ("Psi", "Ψ"),
    ("Omega", "Ω"),
    ("times", "×"),
    ("cdot", "·"),
    ("div", "÷"),
    ("pm", "±"),
    ("le", "≤"),
    ("leq", "≤"),
    ("ge", "≥"),
    ("geq", "≥"),
    ("ne", "≠"),
    ("neq", "≠"),
    ("approx", "≈"),
    ("sim", "~"),
    ("equiv", "≡"),
    ("infty", "∞"),
    ("sum", "∑"),
    ("prod", "∏"),
    ("int", "∫"),
    ("partial", "∂"),
    ("nabla", "∇"),
    ("in", "∈"),
    ("notin", "∉"),
    ("subset", "⊂"),
    ("subseteq", "⊆"),
    ("cup", "∪"),
    ("cap", "∩"),
    ("emptyset", "∅"),
    ("forall", "∀"),
    ("exists", "∃"),
    ("to", "→"),
    ("rightarrow", "→"),
    ("Rightarrow", "⇒"),
    ("implies", "⇒"),
    ("iff", "⇔"),
    ("mapsto", "↦"),
    ("ldots", "…"),
    ("dots", "…"),
    ("cdots", "…"),
    ("circ", "°"),
    ("quad", " "),
    ("qquad", " "),
    ("left", ""),
    ("right", ""),
];
const DOUBLED: &[(&str, &str)] = &[("C", "ℂ"), ("F", "𝔽"), ("N", "ℕ"), ("P", "ℙ"), ("Q", "ℚ"), ("R", "ℝ"), ("Z", "ℤ")];
const RAISED: (&str, &str) = ("0123456789+-=()abcdefghijklmnoprstuvwxyzT", "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖʳˢᵗᵘᵛʷˣʸᶻᵀ");
const LOWERED: (&str, &str) = ("0123456789+-=()aehijklmnoprstuvx", "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓ");

/// A reply with its formulas in plain characters. Code stays as written, and so do prices.
pub fn plain(text: &str) -> String {
    text.split('`').enumerate().map(|(index, part)| if index % 2 == 1 { part.to_owned() } else { formulas(part) }).collect::<Vec<_>>().join("`")
}

fn formulas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['$', '\\']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let found = [("$$", "$$"), ("$", "$"), ("\\(", "\\)"), ("\\[", "\\]")].iter().find_map(|(open, close)| {
            let inner = rest.strip_prefix(open)?;
            let inner = &inner[..inner.find(close)?];
            let after = &rest[open.len() + inner.len() + close.len()..];
            is_formula(open, inner, after).then_some((inner, after))
        });
        match found {
            Some((inner, after)) => {
                out.push_str(write(inner).trim());
                rest = after;
            }
            None => {
                out.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether what's between two markers is math. A lone $ is usually money and \[ may be an escaped bracket, so the contents need to look like math.
fn is_formula(open: &str, inner: &str, after: &str) -> bool {
    if inner.trim().is_empty() || inner.len() > LONGEST || inner.contains("://") {
        return false;
    }
    if open != "$" {
        return inner.contains(['\\', '^', '_', '=']);
    }
    let tight = !inner.starts_with(char::is_whitespace) && !inner.ends_with(char::is_whitespace) && !after.starts_with(|next: char| next.is_alphanumeric());
    let command = inner.split('\\').skip(1).any(|part| part.starts_with(|next: char| next.is_ascii_alphabetic()));
    tight && !inner.contains('\n') && (command || inner.contains(['^', '_']) || (inner.len() == 1 && inner.starts_with(char::is_alphabetic)))
}

fn write(math: &str) -> String {
    let mut out = String::new();
    let mut rest = math;
    while let Some(next) = rest.chars().next() {
        rest = &rest[next.len_utf8()..];
        match next {
            '\\' => {
                let length = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
                if length == 0 {
                    // \, and \; are spaces, \! is none, and \{ is a brace.
                    let Some(symbol) = rest.chars().next() else { break };
                    rest = &rest[symbol.len_utf8()..];
                    match symbol {
                        ',' | ';' | ':' | ' ' | '\\' => out.push(' '),
                        '!' => {}
                        _ => out.push(symbol),
                    }
                    continue;
                }
                let name = &rest[..length];
                rest = &rest[length..];
                match name {
                    "frac" | "dfrac" | "tfrac" => {
                        let (top, bottom) = (argument(&mut rest), argument(&mut rest));
                        out.push_str(&format!("{}/{}", grouped(&top), grouped(&bottom)));
                    }
                    "sqrt" => out.push_str(&format!("√{}", grouped(&argument(&mut rest)))),
                    "mathbb" => {
                        let set = argument(&mut rest);
                        out.push_str(DOUBLED.iter().find(|(letter, _)| *letter == set).map_or(set.as_str(), |(_, doubled)| doubled));
                    }
                    _ => match WORDS.iter().find(|(word, _)| *word == name) {
                        Some((_, symbol)) => out.push_str(symbol),
                        // A style such as \mathrm gives way to what it styles, and \log or an unknown command to its name.
                        None if rest.starts_with('{') => out.push_str(&argument(&mut rest)),
                        None => out.push_str(name),
                    },
                }
            }
            '^' | '_' => {
                let (from, to) = if next == '^' { RAISED } else { LOWERED };
                let script = argument(&mut rest);
                let small: Option<String> =
                    script.chars().map(|letter| from.chars().position(|known| known == letter).and_then(|at| to.chars().nth(at))).collect();
                match small {
                    Some(small) => out.push_str(&small),
                    None if script == "°" => out.push('°'),
                    // Escaped, so Discord doesn't read a pair of them as italics.
                    None => {
                        let script = if script.chars().count() > 1 { format!("({script})") } else { script };
                        out.push_str(if next == '^' { "^" } else { "\\_" });
                        out.push_str(&script);
                    }
                }
            }
            '{' | '}' => {}
            '*' => out.push_str("\\*"),
            _ => out.push(next),
        }
    }
    out
}

/// What a command or script applies to: the group in braces, a command, or one character.
fn argument(rest: &mut &str) -> String {
    let text = rest.trim_start();
    let end = match text.chars().next() {
        None => 0,
        Some('{') => {
            let mut depth = 0;
            text.char_indices()
                .find(|(_, letter)| {
                    depth += i32::from(*letter == '{') - i32::from(*letter == '}');
                    depth == 0
                })
                .map_or(text.len(), |(at, _)| at + 1)
        }
        Some('\\') => {
            let name = 1 + text[1..].bytes().take_while(u8::is_ascii_alphabetic).count();
            let mut group = &text[name..];
            if name == 1 {
                1 + group.chars().next().map_or(0, char::len_utf8)
            } else if group.starts_with('{') {
                // \mathbb{Q} is one argument.
                argument(&mut group);
                text.len() - group.len()
            } else {
                name
            }
        }
        Some(letter) => letter.len_utf8(),
    };
    let (taken, after) = text.split_at(end);
    *rest = after;
    write(taken)
}

fn grouped(text: &str) -> String {
    if text.chars().all(char::is_alphanumeric) { text.to_owned() } else { format!("({text})") }
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn formulas_read_as_plain_text() {
        for (written, shown) in [
            (r"for $\mathrm{GL}_n$ over number fields", "for GLₙ over number fields"),
            (r"of $\lambda = 1/4$ Maass forms", "of λ = 1/4 Maass forms"),
            (r"$x^2 + y_{10} \leq \frac{a+b}{2}$.", "x² + y₁₀ ≤ (a+b)/2."),
            (r"\(E = mc^2\) and \[\sqrt{2} \in \mathbb{R}\]", "E = mc² and √2 ∈ ℝ"),
            (r"$$\sum_{i=1}^{n} i$$", "∑ᵢ₌₁ⁿ i"),
            (r"$\mathrm{Gal}(\overline{\mathbb{Q}}/\mathbb{Q})$", "Gal(ℚ/ℚ)"),
            (r"$e^{i\pi}$, $x_\mathrm{max}$, $90^\circ$", "e^(iπ), xₘₐₓ, 90°"),
            (r"for all $n$", "for all n"),
            (r"$L_Q$ and $\log x$", "L\\_Q and log x"),
        ] {
            assert_eq!(plain(written), shown);
        }
    }

    #[test]
    fn prices_code_and_paths_stay_as_written() {
        for text in [
            "$20/month standard, $200/month for the my_lid tier",
            "**$1,000 margin ($5,000 notional)** from **$44,791.91**",
            "between $5 and $10, or $AAPL and $BTC",
            "a $5_000 bet, then $6",
            r"`$\lambda$` and ```sh
echo $HOME_DIR $PATH_X
```",
            r"C:\Users\sam, ¯\_(ツ)_/¯ and \*not bold\*",
            r"see \[1\], \(sic\) and \(a note",
            "costs $",
            "¥5 \\",
        ] {
            assert_eq!(plain(text), text);
        }
    }

    #[test]
    fn unfinished_formulas_never_panic() {
        for text in [r"$\frac{a$", r"$x^$", r"$\$", r"$_{é$", r"\(\\)", r"$\frac{}{}$", r"$^\é$", r"\[=\"] {
            plain(text);
        }
    }
}
