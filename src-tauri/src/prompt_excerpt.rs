use crate::types::{Phrase, PhraseRange};
use regex::Regex;
use std::sync::OnceLock;

struct ExcerptRegexes {
    explicit_marker: Regex,
    persona: Regex,
    git_setup: Regex,
    context_header: Regex,
    paragraph_split: Regex,
    leading_punct: Regex,
    whitespace: Regex,
}

fn excerpt_regexes() -> &'static ExcerptRegexes {
    static RE: OnceLock<ExcerptRegexes> = OnceLock::new();
    RE.get_or_init(|| ExcerptRegexes {
        explicit_marker: Regex::new(
            r"(?i)(?:^|\n)\s*(?:#+\s*|\*\*)?(?:tarea|task|objetivo|goal|prompt|petici[oó]n|issue|bug|feature|todo|cambio|requerimiento)\b[:\s\-*]*"
        ).unwrap(),
        persona: Regex::new(
            r"(?i)^(?:#+\s*)?(?:eres (?:un|una)|you are (?:a|an)|act (?:as|like)|as an?|asume el rol|tu rol es|your role is|comportate como|compórtate como|imagina que eres|pretend you are|assume the role)\b"
        ).unwrap(),
        git_setup: Regex::new(
            r"(?i)^(?:#+\s*)?(?:vete a la rama|cambia a la rama|sit[uú]ate en la rama|checkout\b|haz git pull|haz pull|git checkout|git pull|pull the latest|clona el repo|actualiza la rama|antes de empezar haz pull)\b"
        ).unwrap(),
        context_header: Regex::new(
            r"(?i)^(?:#+\s*)?(?:contexto|context|reglas|rules|directrices|guidelines|instrucciones generales|general instructions|system instructions)\b[:\s]*$"
        ).unwrap(),
        paragraph_split: Regex::new(r"\n\s*\n").unwrap(),
        leading_punct: Regex::new(r"^[#*>\-\s]+").unwrap(),
        whitespace: Regex::new(r"\s+").unwrap(),
    })
}

/// Removes the exact spans corresponding to inserted saved phrases (UTF-16 offsets)
/// so phrase content never leaks into session summaries.
pub fn strip_phrase_spans(prompt: &str, ranges: Option<&[PhraseRange]>) -> String {
    let Some(ranges) = ranges else {
        return prompt.to_string();
    };
    if prompt.is_empty() || ranges.is_empty() {
        return prompt.to_string();
    }

    let mut units: Vec<u16> = prompt.encode_utf16().collect();
    let mut sorted: Vec<&PhraseRange> = ranges.iter().collect();
    sorted.sort_by(|a, b| b.start.cmp(&a.start));

    for r in sorted {
        let start = r.start.min(units.len());
        let end = r.end.min(units.len());
        if end > start {
            units.drain(start..end);
        }
    }

    String::from_utf16_lossy(&units)
}

fn truncate_excerpt(flat: &str, max: usize) -> String {
    if flat.chars().count() <= max {
        return flat.to_string();
    }
    let keep = max.saturating_sub(1);
    let prefix: String = flat.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

/// Extracts a concise, meaningful task excerpt from a prompt, bypassing leading
/// saved phrases, persona definitions, git setup instructions, and context headers.
pub fn prompt_excerpt(
    prompt: &str,
    max: usize,
    phrases: Option<&[Phrase]>,
    phrase_ranges: Option<&[PhraseRange]>,
) -> String {
    let prompt = strip_phrase_spans(prompt, phrase_ranges);
    if prompt.is_empty() {
        return String::new();
    }

    let mut cleaned = prompt.replace("\r\n", "\n").replace('"', "").trim().to_string();
    if cleaned.is_empty() {
        return String::new();
    }

    // 1. Strip matching saved phrase from the start if present
    if let Some(phrases) = phrases {
        for phrase in phrases {
            let p_text = phrase
                .content
                .replace("\r\n", "\n")
                .replace('"', "")
                .trim()
                .to_string();
            if !p_text.is_empty() && cleaned.starts_with(&p_text) {
                cleaned = cleaned[p_text.len()..].trim().to_string();
                break;
            }
        }
    }

    let re = excerpt_regexes();

    // 2. Check for explicit task or objective marker
    if let Some(m) = re.explicit_marker.find(&cleaned) {
        let candidate = cleaned[m.end()..].trim();
        if !candidate.is_empty() {
            let flat = re.whitespace.replace_all(candidate, " ");
            let flat = flat.trim();
            return truncate_excerpt(flat, max);
        }
    }

    // 3. Find first non-boilerplate paragraph and take text from there onwards
    let paragraphs: Vec<&str> = re
        .paragraph_split
        .split(&cleaned)
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect();

    let mut start_index = 0;
    for (i, para) in paragraphs.iter().enumerate() {
        if re.persona.is_match(para)
            || re.git_setup.is_match(para)
            || re.context_header.is_match(para)
        {
            start_index = i + 1;
        } else {
            break;
        }
    }

    let relevant = if start_index < paragraphs.len() {
        &paragraphs[start_index..]
    } else {
        &paragraphs[..]
    };

    let joined = relevant.join(" ");
    let text = re.leading_punct.replace(&joined, "");
    let flat = re.whitespace.replace_all(&text, " ");
    let flat = flat.trim();
    if flat.is_empty() {
        return String::new();
    }

    truncate_excerpt(flat, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phrase(content: &str) -> Phrase {
        Phrase {
            content: content.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn skips_leading_persona_and_git_setup_boilerplate() {
        let prompt = [
            "Eres un experto full stack en python, react y azure.",
            "",
            "Vete a la rama develop y haz pull para tener lo último.",
            "",
            "puede ser que a partir de 70 no se puedan almacenar más sesiones",
            "",
            "Itera hasta que lo tengas.",
        ]
        .join("\n");

        let excerpt = prompt_excerpt(&prompt, 200, None, None);
        assert!(excerpt.contains("puede ser que a partir de 70"));
        assert!(!excerpt.contains("Eres un experto"));
        assert!(!excerpt.contains("Vete a la rama develop"));
    }

    #[test]
    fn extracts_explicit_marker_task() {
        let prompt = [
            "# Contexto",
            "Aplicación para gestionar prompts.",
            "",
            "# Tarea: Arreglar el bug de cierre de sesiones",
            "El botón no responde.",
        ]
        .join("\n");

        let excerpt = prompt_excerpt(&prompt, 200, None, None);
        assert!(excerpt.starts_with("Arreglar el bug de cierre de sesiones"));
        assert!(!excerpt.contains("Aplicación para gestionar"));
    }

    #[test]
    fn strips_saved_phrase_at_start() {
        let header = "Eres un desarrollador experto.\nReglas del proyecto: no romper.";
        let prompt = format!("{header}\n\nImplementa soporte para Antigravity.");
        let excerpt = prompt_excerpt(&prompt, 200, Some(&[phrase(header)]), None);
        assert_eq!(excerpt, "Implementa soporte para Antigravity.");
    }

    #[test]
    fn strips_quotes_and_truncates() {
        let excerpt = prompt_excerpt("Fix the \"auth\" timeout\n\nwith   spaces", 200, None, None);
        assert_eq!(excerpt, "Fix the auth timeout with spaces");

        let long = "A".repeat(250);
        let truncated = prompt_excerpt(&long, 50, None, None);
        assert_eq!(truncated.chars().count(), 50);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn strips_phrase_spans_with_utf16_offsets() {
        let prefix = "Nota previa con ñ.\n";
        let header = "Eres un experto en React.\nReglas: código limpio.";
        let prompt = format!("{prefix}{header}\n\nArregla el bug de render.");
        let start = prefix.encode_utf16().count();
        let end = start + header.encode_utf16().count();

        let excerpt = prompt_excerpt(
            &prompt,
            200,
            Some(&[phrase(header)]),
            Some(&[PhraseRange {
                start,
                end,
                ..Default::default()
            }]),
        );
        assert!(excerpt.contains("Arregla el bug de render."));
        assert!(!excerpt.contains("Eres un experto"));
    }
}
