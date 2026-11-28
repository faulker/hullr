//! `--format`: the part of Go's text/template that Docker users rely on.
//!
//! Supported: fields (`.A.B`), `json join split upper lower title len index
//! truncate print println eq ne not and or`, pipelines, parentheses, and
//! `if`/`else`/`range`/`end` with `{{-`/`-}}` trimming.

use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::iter::Peekable;
use std::vec::IntoIter;

#[derive(Debug, Clone)]
enum Expr {
    Path(Vec<String>),
    Lit(Value),
    Call(String, Vec<Expr>),
    /// `(expr).field`
    Field(Box<Expr>, Vec<String>),
}

#[derive(Debug)]
enum Node {
    Text(String),
    Out(Expr),
    If(Expr, Vec<Node>, Vec<Node>),
    Range(Expr, Vec<Node>, Vec<Node>),
}

#[derive(Debug)]
pub struct Template(Vec<Node>);

/// Text and `{{ action }}` pieces, with trim markers applied.
fn pieces(src: &str) -> Result<Vec<(bool, String)>> {
    let mut out: Vec<(bool, String)> = vec![];
    let (mut rest, mut trim) = (src, false);
    while let Some(i) = rest.find("{{") {
        let j = i + rest[i..].find("}}").ok_or_else(|| anyhow!("unclosed '{{{{' in template"))?;
        let mut action = &rest[i + 2..j];
        let mut text = if trim { rest[..i].trim_start() } else { &rest[..i] };
        if let Some(a) = action.strip_prefix("- ") {
            action = a;
            text = text.trim_end();
        }
        trim = action.ends_with(" -");
        out.push((false, text.to_string()));
        out.push((true, action.trim_end_matches(" -").trim().to_string()));
        rest = &rest[j + 2..];
    }
    out.push((false, if trim { rest.trim_start() } else { rest }.to_string()));
    Ok(out)
}

/// Split an action into tokens; strings keep their opening quote.
fn tokens(s: &str) -> Result<Vec<String>> {
    let mut out = vec![];
    let mut it = s.chars().peekable();
    while let Some(&c) = it.peek() {
        match c {
            c if c.is_whitespace() => {
                it.next();
            }
            '|' | '(' | ')' => {
                out.push(c.to_string());
                it.next();
            }
            '"' | '`' => {
                it.next();
                let mut t = String::from('"');
                loop {
                    match it.next() {
                        Some(x) if x == c => break,
                        Some('\\') if c == '"' => t.push(match it.next() {
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some(x) => x,
                            None => bail!("unclosed string in template"),
                        }),
                        Some(x) => t.push(x),
                        None => bail!("unclosed string in template"),
                    }
                }
                out.push(t);
            }
            _ => {
                let mut t = String::new();
                while let Some(&x) = it.peek() {
                    if x.is_whitespace() || "|()\"`".contains(x) {
                        break;
                    }
                    t.push(x);
                    it.next();
                }
                out.push(t);
            }
        }
    }
    Ok(out)
}

type Tokens = Peekable<IntoIter<String>>;

fn path(t: &str) -> Vec<String> {
    t.split('.').filter(|p| !p.is_empty()).map(String::from).collect()
}

/// One operand, or None at the end of a command.
fn operand(t: &mut Tokens) -> Result<Option<Expr>> {
    let Some(tok) = t.peek().cloned() else { return Ok(None) };
    if tok == "|" || tok == ")" {
        return Ok(None);
    }
    t.next();
    if tok == "(" {
        let e = pipeline(t)?;
        if t.next().as_deref() != Some(")") {
            bail!("missing ')' in template");
        }
        if t.peek().is_some_and(|n| n.starts_with('.') && n.len() > 1) {
            return Ok(Some(Expr::Field(Box::new(e), path(&t.next().unwrap_or_default()))));
        }
        return Ok(Some(e));
    }
    Ok(Some(if let Some(s) = tok.strip_prefix('"') {
        Expr::Lit(s.into())
    } else if tok.starts_with('.') {
        Expr::Path(path(&tok))
    } else if tok == "true" || tok == "false" {
        Expr::Lit((tok == "true").into())
    } else if let Ok(n) = tok.parse::<i64>() {
        Expr::Lit(n.into())
    } else {
        Expr::Call(tok, vec![])
    }))
}

fn pipeline(t: &mut Tokens) -> Result<Expr> {
    let mut piped: Option<Expr> = None;
    loop {
        let mut e = operand(t)?.ok_or_else(|| anyhow!("empty command in template"))?;
        let mut args = vec![];
        while let Some(a) = operand(t)? {
            args.push(a);
        }
        args.extend(piped.take());
        match &mut e {
            Expr::Call(_, a) => *a = args,
            _ if args.is_empty() => {}
            _ => bail!("template value is not a function"),
        }
        if t.peek().map(String::as_str) != Some("|") {
            return Ok(e);
        }
        t.next();
        piped = Some(e);
    }
}

fn expr(s: &str) -> Result<Expr> {
    let mut t = tokens(s)?.into_iter().peekable();
    let e = pipeline(&mut t)?;
    match t.next() {
        Some(x) => bail!("unexpected '{x}' in template"),
        None => Ok(e),
    }
}

/// Parse nodes until `else`/`end` (returned) or the end of input.
fn nodes(it: &mut IntoIter<(bool, String)>) -> Result<(Vec<Node>, Option<String>)> {
    let mut out = vec![];
    while let Some((action, s)) = it.next() {
        if !action {
            out.push(Node::Text(s));
            continue;
        }
        let (word, rest) = s.split_once(char::is_whitespace).unwrap_or((s.as_str(), ""));
        match word {
            "end" | "else" => return Ok((out, Some(s))),
            "if" | "range" => out.push(block(word, rest, it)?),
            w if w.starts_with("/*") => {}
            _ => out.push(Node::Out(expr(&s)?)),
        }
    }
    Ok((out, None))
}

fn block(word: &str, cond: &str, it: &mut IntoIter<(bool, String)>) -> Result<Node> {
    let cond = expr(cond)?;
    let (body, end) = nodes(it)?;
    let other = match end.as_deref() {
        Some("end") => vec![],
        Some("else") => match nodes(it)? {
            (n, Some(e)) if e == "end" => n,
            _ => bail!("missing {{{{end}}}} in template"),
        },
        Some(e) if e.starts_with("else if ") => vec![block("if", &e[8..], it)?],
        _ => bail!("missing {{{{end}}}} in template"),
    };
    Ok(if word == "if" { Node::If(cond, body, other) } else { Node::Range(cond, body, other) })
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// How Go prints a value.
fn show(v: &Value) -> String {
    match v {
        Value::Null => "<no value>".into(),
        Value::String(s) => s.clone(),
        Value::Array(a) => format!("[{}]", a.iter().map(show).collect::<Vec<_>>().join(" ")),
        Value::Object(o) => format!("map[{}]", o.iter().map(|(k, v)| format!("{k}:{}", show(v))).collect::<Vec<_>>().join(" ")),
        v => v.to_string(),
    }
}

struct Ctx<'a> {
    root: &'a Value,
    dot: &'a Value,
}

impl Ctx<'_> {
    fn lookup(&self, start: &Value, path: &[String]) -> Result<Value> {
        let mut v = start;
        for (i, p) in path.iter().enumerate() {
            v = match v {
                Value::Object(o) => match o.get(p) {
                    Some(x) => x,
                    // A typo in a top-level field is an error, as in Docker.
                    None if i == 0 && std::ptr::eq(start, self.root) => {
                        let known: Vec<&str> = o.keys().map(String::as_str).collect();
                        bail!("no field '.{p}' (available: {})", known.join(", "))
                    }
                    None => &Value::Null,
                },
                Value::Null => &Value::Null,
                _ => bail!("'.{p}' is not available on {}", show(v)),
            };
        }
        Ok(v.clone())
    }

    fn eval(&self, e: &Expr) -> Result<Value> {
        match e {
            Expr::Lit(v) => Ok(v.clone()),
            Expr::Path(p) => self.lookup(self.dot, p),
            Expr::Field(e, p) => self.lookup(&self.eval(e)?, p),
            Expr::Call(name, args) => {
                let a = args.iter().map(|x| self.eval(x)).collect::<Result<Vec<_>>>()?;
                call(name, &a)
            }
        }
    }

    fn render(&self, nodes: &[Node], out: &mut String) -> Result<()> {
        for n in nodes {
            match n {
                Node::Text(t) => out.push_str(t),
                Node::Out(e) => out.push_str(&show(&self.eval(e)?)),
                Node::If(c, yes, no) => self.render(if truthy(&self.eval(c)?) { yes } else { no }, out)?,
                Node::Range(c, body, empty) => {
                    let items: Vec<Value> = match self.eval(c)? {
                        Value::Array(a) => a,
                        Value::Object(o) => o.into_iter().map(|(_, v)| v).collect(),
                        Value::Null => vec![],
                        v => bail!("cannot range over {}", show(&v)),
                    };
                    if items.is_empty() {
                        self.render(empty, out)?;
                    }
                    for dot in &items {
                        Ctx { root: self.root, dot }.render(body, out)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn call(name: &str, a: &[Value]) -> Result<Value> {
    let arg = |i: usize| a.get(i).ok_or_else(|| anyhow!("template function '{name}' needs more arguments"));
    let text = |i: usize| arg(i).map(show);
    Ok(match name {
        "json" => serde_json::to_string(arg(0)?)?.into(),
        "upper" => text(0)?.to_uppercase().into(),
        "lower" => text(0)?.to_lowercase().into(),
        "title" => {
            let s = text(0)?;
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default().into()
        }
        "len" => match arg(0)? {
            Value::Array(v) => v.len().into(),
            Value::Object(v) => v.len().into(),
            Value::Null => 0.into(),
            v => show(v).len().into(),
        },
        "join" => match arg(0)? {
            Value::Array(v) => v.iter().map(show).collect::<Vec<_>>().join(&text(1)?).into(),
            Value::Null => "".into(),
            v => bail!("cannot join {}", show(v)),
        },
        "split" => text(0)?.split(&text(1)?).map(Value::from).collect::<Vec<_>>().into(),
        "truncate" => text(0)?.chars().take(arg(1)?.as_u64().unwrap_or(0) as usize).collect::<String>().into(),
        "print" => a.iter().map(show).collect::<String>().into(),
        "println" => (a.iter().map(show).collect::<Vec<_>>().join(" ") + "\n").into(),
        "index" => {
            let mut v = arg(0)?.clone();
            for k in &a[1..] {
                v = match (&v, k) {
                    (Value::Array(l), Value::Number(n)) => l
                        .get(n.as_u64().unwrap_or(u64::MAX) as usize)
                        .cloned()
                        .ok_or_else(|| anyhow!("index {n} is out of range"))?,
                    // A missing map key is an empty value, as in Go.
                    (Value::Object(o), k) => o.get(&show(k)).cloned().unwrap_or_else(|| "".into()),
                    (Value::Null, _) => "".into(),
                    (v, _) => bail!("cannot index {}", show(v)),
                };
            }
            v
        }
        "eq" => {
            let first = arg(0)?;
            a[1..].iter().any(|v| v == first).into()
        }
        "ne" => (arg(0)? != arg(1)?).into(),
        "not" => (!truthy(arg(0)?)).into(),
        "and" => a.iter().find(|v| !truthy(v)).or(a.last()).cloned().unwrap_or(Value::Null),
        "or" => a.iter().find(|v| truthy(v)).or(a.last()).cloned().unwrap_or(Value::Null),
        _ => bail!("unknown template function '{name}'"),
    })
}

impl Template {
    pub fn parse(src: &str) -> Result<Self> {
        let mut it = pieces(src)?.into_iter();
        match nodes(&mut it)? {
            (n, None) => Ok(Self(n)),
            (_, Some(w)) => bail!("unexpected {{{{{w}}}}} in template"),
        }
    }

    pub fn render(&self, v: &Value) -> Result<String> {
        let mut out = String::new();
        Ctx { root: v, dot: v }.render(&self.0, &mut out)?;
        Ok(out)
    }
}

/// Render one object for `--format` (`json` or a template).
pub fn object(format: &str, v: &Value) -> Result<String> {
    Template::parse(if format == "json" { "{{json .}}" } else { format })?.render(v)
}

/// Render rows as lines. `headers` maps fields to column titles; the first
/// line is the header when the format is a table.
pub fn lines(format: &str, headers: &[(&str, &str)], rows: &[Value]) -> Result<Vec<String>> {
    let unescape = |s: &str| s.replace("\\t", "\t").replace("\\n", "\n");
    let Some(t) = format.strip_prefix("table") else {
        let src = if format == "json" { "{{json .}}".into() } else { unescape(format) };
        let t = Template::parse(&src)?;
        return rows.iter().map(|r| t.render(r)).collect();
    };
    let t = Template::parse(&unescape(t.trim_start()))?;
    let head: Value = headers.iter().map(|(k, h)| (k.to_string(), Value::from(*h))).collect::<serde_json::Map<_, _>>().into();
    let mut cells: Vec<Vec<String>> = vec![];
    for r in std::iter::once(&head).chain(rows) {
        cells.push(t.render(r)?.split('\t').map(String::from).collect());
    }
    let columns = cells.iter().map(Vec::len).max().unwrap_or(0);
    let width = |i: usize| cells.iter().filter_map(|r| r.get(i)).map(|c| c.chars().count()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns).map(width).collect();
    Ok(cells
        .iter()
        .map(|r| {
            let padded = r.iter().enumerate().map(|(i, c)| match i + 1 < r.len() {
                true => format!("{c}{}", " ".repeat(widths[i] - c.chars().count() + 3)),
                false => c.clone(),
            });
            padded.collect()
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(t: &str) -> String {
        let v = json!({
            "Name": "web", "Labels": {"a.b": "x", "c": "y"}, "Ports": [{"P": 80}, {"P": 443}],
            "State": {"Running": true, "Code": 0}, "Args": ["a", "b"], "Empty": [],
        });
        Template::parse(t).and_then(|t| t.render(&v)).unwrap_or_else(|e| format!("ERR {e}"))
    }

    #[test]
    fn templates() {
        assert_eq!(r("{{.Name}}/{{ .State.Running }}"), "web/true");
        assert_eq!(r("{{json .Args}} {{join .Args \",\"}} {{len .Args}}"), r#"["a","b"] a,b 2"#);
        assert_eq!(r(r#"{{index .Labels "a.b"}}|{{index .Labels "zz"}}|{{index .Args 1}}"#), "x||b");
        assert_eq!(r("{{range .Ports}}{{.P}};{{end}}"), "80;443;");
        assert_eq!(r("{{range .Empty}}x{{else}}none{{end}}"), "none");
        assert_eq!(r("{{if .State.Code}}bad{{else if .State.Running}}up{{else}}down{{end}}"), "up");
        assert_eq!(r("{{.Name | upper | printf}}").split(' ').next(), Some("ERR"));
        assert_eq!(r("{{.Name | upper}} {{title .Name}} {{(index .Ports 0).P}}"), "WEB Web 80");
        assert_eq!(r(r#"{{if eq .Name "web"}}y{{end}}{{if not .Empty}}e{{end}}"#), "ye");
        assert_eq!(r("a {{- .Name -}} b"), "awebb");
        assert_eq!(r("{{.State.Nope}} {{.Args}} {{.Labels}}"), "<no value> [a b] map[a.b:x c:y]");
        for bad in ["{{.Nope}}", "{{.Name", "{{if .Name}}", "{{end}}", "{{.Name.X}}", "{{index .Args 9}}", "{{join}}"] {
            assert!(r(bad).starts_with("ERR"), "{bad}: {}", r(bad));
        }
    }

    #[test]
    fn rows() {
        let rows = [json!({"ID": "1", "N": "long"}), json!({"ID": "222", "N": "x"})];
        let h = [("ID", "CONTAINER ID"), ("N", "NAMES")];
        assert_eq!(lines("table {{.ID}}\\t{{.N}}", &h, &rows).unwrap(), ["CONTAINER ID   NAMES", "1              long", "222            x"]);
        assert_eq!(lines("{{.N}}", &h, &rows).unwrap(), ["long", "x"]);
        assert_eq!(lines("json", &h, &rows).unwrap()[0], r#"{"ID":"1","N":"long"}"#);
        assert!(lines("table {{.Zip}}", &h, &rows).is_err());
        assert_eq!(object("json", &json!({"a": 1})).unwrap(), r#"{"a":1}"#);
    }
}
