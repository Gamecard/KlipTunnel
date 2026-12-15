//! Makros und ihre Parameter aus `configfile.config`.

use core_types::MacroInfo;
use serde_json::Value;

/// `objects`: Namen aus `printer.objects.list`, `config`: Abschnitte der printer.cfg (Rohtext).
pub(crate) fn collect(objects: &[String], config: &Value) -> Vec<MacroInfo> {
    let sections = config.as_object();
    let mut macros: Vec<MacroInfo> = objects
        .iter()
        .filter_map(|object| {
            let name = object.strip_prefix("gcode_macro ")?.trim();
            if name.is_empty() || name.starts_with('_') {
                return None;
            }
            let section = sections.and_then(|s| {
                s.get(object).or_else(|| s.iter().find(|(k, _)| k.eq_ignore_ascii_case(object)).map(|(_, v)| v))
            });
            let field = |key: &str| section.and_then(|s| s.get(key)).and_then(Value::as_str).unwrap_or_default();
            Some(MacroInfo { name: name.to_owned(), description: field("description").trim().to_owned(), params: params(field("gcode")) })
        })
        .collect();
    macros.sort_by_key(|m| m.name.to_lowercase());
    macros
}

/// Findet `params.NAME`, `params['NAME']` und `params.get('NAME', …)` samt `|default(…)`.
fn params(gcode: &str) -> Vec<(String, Option<String>)> {
    let source = strip_comments(gcode);
    let mut found: Vec<(String, Option<String>)> = Vec::new();
    let mut rest = source.as_str();
    let mut previous = None;
    while let Some(at) = rest.find("params") {
        let before = rest[..at].chars().next_back().or(previous);
        rest = &rest[at + "params".len()..];
        previous = Some('s');
        // „rawparams“ oder „x.params“ ist etwas anderes.
        if before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.')) {
            continue;
        }
        let Some((name, default, _)) = reference(rest) else { continue };
        let name = name.to_uppercase();
        match found.iter_mut().find(|(n, _)| *n == name) {
            Some((_, known)) => *known = known.take().or(default),
            None => found.push((name, default)),
        }
    }
    found
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("{#") {
        out.push_str(&rest[..start]);
        rest = rest[start..].find("#}").map_or("", |end| &rest[start + end + 2..]);
    }
    out + rest
}

/// Liest den Zugriff direkt hinter `params`; liefert Name, Vorgabe und den restlichen Text.
fn reference(s: &str) -> Option<(String, Option<String>, &str)> {
    let (name, mut default, mut rest) = if let Some(s) = s.strip_prefix('.') {
        let end = s.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(s.len());
        let (name, rest) = s.split_at(end);
        if name.is_empty() {
            return None;
        }
        if let Some(args) = rest.strip_prefix('(') {
            // Methode des Wörterbuchs: nur get() nennt einen Parameter.
            let (args, rest) = arguments(args)?;
            if name != "get" {
                return None;
            }
            let mut args = args.into_iter();
            (literal(args.next()?)?, args.next().and_then(literal), rest)
        } else {
            (name.to_owned(), None, rest)
        }
    } else {
        let inner = s.strip_prefix('[')?.trim_start();
        let quote = inner.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        let (name, rest) = inner[1..].split_once(quote)?;
        (name.to_owned(), None, rest.trim_start().strip_prefix(']')?)
    };
    // Filterkette: |int|default(5)|float
    while let Some(filter) = rest.trim_start().strip_prefix('|') {
        let filter = filter.trim_start();
        let end = filter.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(filter.len());
        let (filter_name, tail) = filter.split_at(end);
        if filter_name.is_empty() {
            break;
        }
        rest = tail;
        if let Some(args) = tail.trim_start().strip_prefix('(') {
            let (args, after) = arguments(args)?;
            if default.is_none() && matches!(filter_name, "default" | "d") {
                default = args.first().copied().and_then(literal);
            }
            rest = after;
        }
    }
    Some((name, default, rest))
}

/// Zerlegt den Inhalt einer (schon geöffneten) Klammer an den Kommas der obersten Ebene.
fn arguments(s: &str) -> Option<(Vec<&str>, &str)> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut start = 0;
    let mut args = Vec::new();
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')') if depth == 0 => {
                args.push(s[start..i].trim());
                return Some((args, &s[i + 1..]));
            }
            (None, ')' | ']' | '}') => depth = depth.saturating_sub(1),
            (None, ',') if depth == 0 => {
                args.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// Nur feste Werte taugen als Vorbelegung; Ausdrücke (`printer.…`) kann erst Klipper auswerten.
fn literal(arg: &str) -> Option<String> {
    let arg = arg.trim();
    let unquoted = ['\'', '"'].iter().find_map(|q| arg.strip_prefix(*q)?.strip_suffix(*q).filter(|s| !s.contains(*q)));
    if let Some(s) = unquoted {
        return Some(s.to_owned());
    }
    let is_word = matches!(arg.to_ascii_lowercase().as_str(), "true" | "false");
    (arg.parse::<f64>().is_ok_and(f64::is_finite) || is_word).then(|| arg.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn p(gcode: &str) -> Vec<(String, Option<String>)> {
        params(gcode)
    }
    fn e(n: &str, d: Option<&str>) -> (String, Option<String>) {
        (n.to_owned(), d.map(str::to_owned))
    }

    #[test]
    fn parameters() {
        assert_eq!(p("{% set T = params.TEMP|default(200)|float %}"), [e("TEMP", Some("200"))]);
        assert_eq!(p("{params.a | int | default( -1.5 )}"), [e("A", Some("-1.5"))]);
        assert_eq!(p("{params.M|default('PLA, weiß (neu)')}"), [e("M", Some("PLA, weiß (neu)"))]);
        assert_eq!(p("{params.X|default(printer.toolhead.position.x)}"), [e("X", None)]);
        assert_eq!(p("{params['Y']|d(3)} {params.get(\"Z\", 4)}"), [e("Y", Some("3")), e("Z", Some("4"))]);
        assert_eq!(p("{rawparams} {foo.params.X} {params} {params.items()} {printer.params}"), []);
        assert_eq!(p("{% if params.S %}{params.S|default(1)}{% endif %}{params.S|default(2)}"), [e("S", Some("1"))]);
        assert_eq!(p("{# params.ALT #}{params.NEU}"), [e("NEU", None)]);
        assert_eq!(p("{params.K|default(("), []);
        assert_eq!(p("{params.N|default(none)}ä params."), [e("N", None)]);
        assert_eq!(p("paramsparams.B"), []);
    }

    #[test]
    fn macro_list() {
        let objects: Vec<String> =
            ["gcode_macro PURGE", "gcode_macro _intern", "extruder", "gcode_macro Anheizen"].map(str::to_owned).to_vec();
        let config = json!({"gcode_macro PURGE": {"description": " Spült ", "gcode": "G1 E{params.LEN|default(5)}"},
                            "gcode_macro anheizen": {"gcode": "M117"}});
        let m = collect(&objects, &config);
        assert_eq!(m.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Anheizen", "PURGE"]);
        assert_eq!((m[1].description.as_str(), &m[1].params), ("Spült", &vec![e("LEN", Some("5"))]));
        assert_eq!(collect(&objects, &Value::Null).len(), 2);
    }
}
