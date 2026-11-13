//! Generates the client from `api/openapi/agents.json` (§5.3, §14.9): one
//! type per component schema and one method per operation. Covers the subset
//! of OpenAPI 3.1 that the sidecar's zod schemas produce: objects, string
//! enums, arrays, refs, free-form objects, optional fields, path and query
//! parameters, JSON bodies, event streams, and answers with no content.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;

const SPEC: &str = "../../api/openapi/agents.json";

fn main() {
    println!("cargo:rerun-if-changed={SPEC}");
    let spec: Value =
        serde_json::from_str(&std::fs::read_to_string(SPEC).expect("reading agents.json"))
            .expect("agents.json is JSON");
    let mut out = String::new();
    let mut extra = BTreeMap::new();
    for (name, schema) in spec["components"]["schemas"].as_object().expect("schemas") {
        object(&mut out, &mut extra, &type_name(name), schema);
    }
    for def in extra.values() {
        out += def;
    }
    out += "\nimpl Client {\n";
    for (path, item) in spec["paths"].as_object().expect("paths") {
        for (method, op) in item.as_object().expect("path item") {
            operation(&mut out, &mut extra, path, method, op);
        }
    }
    out += "}\n";
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("agents.rs");
    std::fs::write(dest, out).unwrap();
}

/// `AgentsThreadState` is `ThreadState`: the prefix only keeps the sidecar's
/// names apart from apid's in documents that merge both.
fn type_name(schema: &str) -> String {
    schema.strip_prefix("Agents").unwrap_or(schema).to_owned()
}

fn camel(snake: &str) -> String {
    snake
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect::<String>())
                .unwrap_or_default()
        })
        .collect()
}

fn ident(name: &str) -> String {
    match name {
        "type" | "ref" | "mod" | "move" | "self" => format!("r#{name}"),
        n => n.to_owned(),
    }
}

fn doc(out: &mut String, indent: &str, schema: &Value) {
    if let Some(d) = schema["description"].as_str() {
        for line in d.lines() {
            let _ = writeln!(out, "{indent}/// {line}");
        }
    }
}

/// The Rust type of a schema; named enums go into `extra`.
fn rust_type(extra: &mut BTreeMap<String, String>, owner: &str, field: &str, s: &Value) -> String {
    if let Some(r) = s["$ref"].as_str() {
        return type_name(r.rsplit('/').next().unwrap());
    }
    if let Some(values) = s["enum"].as_array() {
        let name = format!("{owner}{}", camel(field));
        let mut def = format!(
            "\n#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]\npub enum {name} {{\n"
        );
        for v in values {
            let v = v.as_str().expect("string enum");
            let _ = writeln!(def, "    #[serde(rename = {v:?})]\n    {},", camel(v));
        }
        def += "}\n";
        extra.insert(name.clone(), def);
        return name;
    }
    let ty = match &s["type"] {
        Value::Array(types) => types
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .unwrap_or("null")
            .to_owned(),
        Value::String(t) => t.clone(),
        _ => String::new(),
    };
    match ty.as_str() {
        "string" if s["format"] == "uuid" => "uuid::Uuid".into(),
        "string" => "String".into(),
        "integer" => "i64".into(),
        "number" => "f64".into(),
        "boolean" => "bool".into(),
        "array" => format!("Vec<{}>", rust_type(extra, owner, field, &s["items"])),
        "object" if s.get("properties").is_none() => {
            "serde_json::Map<String, serde_json::Value>".into()
        }
        "object" => {
            let name = format!("{owner}{}", camel(field));
            let mut def = String::new();
            object(&mut def, extra, &name, s);
            extra.insert(name.clone(), def);
            name
        }
        _ => "serde_json::Value".into(),
    }
}

fn object(out: &mut String, extra: &mut BTreeMap<String, String>, name: &str, s: &Value) {
    if s.get("enum").is_some() {
        // Defined in `extra`, under its own name.
        rust_type(extra, name, "", s);
        return;
    }
    let required: Vec<&str> = s["required"]
        .as_array()
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    out.push('\n');
    doc(out, "", s);
    let _ = writeln!(
        out,
        "#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]\npub struct {name} {{"
    );
    for (field, fs) in s["properties"].as_object().into_iter().flatten() {
        let ty = rust_type(extra, name, field, fs);
        doc(out, "    ", fs);
        if required.contains(&field.as_str()) {
            let _ = writeln!(out, "    pub {}: {ty},", ident(field));
        } else {
            let _ = writeln!(
                out,
                "    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub {}: Option<{ty}>,",
                ident(field)
            );
        }
    }
    out.push_str("}\n");
}

fn operation(
    out: &mut String,
    extra: &mut BTreeMap<String, String>,
    path: &str,
    method: &str,
    op: &Value,
) {
    let id = op["operationId"].as_str().expect("operationId");
    let owner = camel(id);
    let params: Vec<&Value> = op["parameters"].as_array().into_iter().flatten().collect();
    let mut args = String::new();
    let mut url = format!("\"{path}\"");
    let mut query = Vec::new();
    for p in &params {
        let name = p["name"].as_str().unwrap();
        let ty = rust_type(extra, &owner, name, &p["schema"]);
        match p["in"].as_str() {
            Some("path") => {
                let _ = write!(args, ", {}: &{}", ident(name), borrowed(&ty));
                url = format!(
                    "{url}.replace(\"{{{name}}}\", &{}.to_string())",
                    ident(name)
                );
            }
            Some("query") => {
                let _ = write!(args, ", {}: Option<{ty}>", ident(name));
                query.push(name);
            }
            _ => {}
        }
    }
    let body = &op["requestBody"]["content"]["application/json"]["schema"];
    if !body.is_null() {
        let _ = write!(args, ", body: &{}", rust_type(extra, &owner, "body", body));
    }
    let ok = &op["responses"]["200"]["content"];
    let stream = ok.get("text/event-stream").is_some();
    let empty = op["responses"]["200"].is_null();
    let ret = if stream {
        "reqwest::Response".to_owned()
    } else if empty {
        "()".to_owned()
    } else {
        rust_type(extra, &owner, "response", &ok["application/json"]["schema"])
    };

    if let Some(s) = op["summary"].as_str() {
        let _ = writeln!(out, "    /// {s}");
    }
    let _ = writeln!(
        out,
        "    pub async fn {id}(&self{args}) -> Result<{ret}, Error> {{"
    );
    let _ = writeln!(
        out,
        "        let {}req = self.http.request(reqwest::Method::{}, format!(\"{{}}{{}}\", self.base, {url})).bearer_auth(&self.token);",
        if query.is_empty() && body.is_null() {
            ""
        } else {
            "mut "
        },
        method.to_uppercase()
    );
    for q in &query {
        let _ = writeln!(
            out,
            "        if let Some(v) = &{} {{ req = req.query(&[({q:?}, v.to_string())]); }}",
            ident(q)
        );
    }
    if !body.is_null() {
        out.push_str("        req = req.json(body);\n");
    }
    if stream {
        out.push_str("        check(req.send().await?).await\n    }\n");
    } else if empty {
        out.push_str("        check(req.send().await?).await?;\n        Ok(())\n    }\n");
    } else {
        out.push_str("        Ok(check(req.send().await?).await?.json().await?)\n    }\n");
    }
}

fn borrowed(ty: &str) -> &str {
    if ty == "String" { "str" } else { ty }
}
