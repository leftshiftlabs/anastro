//! A project's notes as a Yjs document (§15.3), laid out as TipTap's
//! collaboration extension (y-prosemirror) lays a ProseMirror document out:
//! an XML fragment named `default`, an element per node (its tag the node's
//! type, its attributes the node's), and runs of text as XML text whose
//! formatting attributes are the marks (`{"bold": {}}`, `{"link": {"href": …}}`).
//!
//! From here the notes saved whole before they were live become a document,
//! and a document becomes Markdown for the project's agents.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use yrs::types::text::Diff;
use yrs::types::xml::{XmlElementPrelim, XmlFragment, XmlOut, XmlTextPrelim};
use yrs::{Any, Doc, Number, Out, ReadTxn, Text, Transact, Xml};

/// The fragment TipTap's collaboration extension edits.
pub const FIELD: &str = "default";

fn any(v: &Value) -> Any {
    match v {
        Value::Null => Any::Null,
        Value::Bool(b) => Any::Bool(*b),
        Value::Number(n) => Any::Number(
            n.as_i64()
                .map_or_else(|| Number::Float(n.as_f64().unwrap_or(0.0)), Number::Int),
        ),
        Value::String(s) => Any::String(s.as_str().into()),
        Value::Array(a) => Any::Array(a.iter().map(any).collect::<Vec<_>>().into()),
        Value::Object(o) => Any::Map(Arc::new(
            o.iter().map(|(k, v)| (k.clone(), any(v))).collect(),
        )),
    }
}

/// A ProseMirror document's JSON (TipTap's `getJSON()`) as a Yjs document.
pub fn from_prosemirror(json: &Value) -> Doc {
    let doc = Doc::new();
    let fragment = doc.get_or_insert_xml_fragment(FIELD);
    let mut txn = doc.transact_mut();
    for node in json["content"].as_array().into_iter().flatten() {
        push_node(&mut txn, &fragment, node);
    }
    drop(txn);
    doc
}

fn push_node<P: XmlFragment>(txn: &mut yrs::TransactionMut, parent: &P, node: &Value) {
    let Some(kind) = node["type"].as_str() else {
        return;
    };
    let el = parent.push_back(txn, XmlElementPrelim::empty(kind));
    for (k, v) in node["attrs"].as_object().into_iter().flatten() {
        if !v.is_null() {
            el.insert_attribute(txn, k.as_str(), any(v));
        }
    }
    // Text children run together in one XML text; other children are elements.
    let mut text: Option<yrs::XmlTextRef> = None;
    for child in node["content"].as_array().into_iter().flatten() {
        if child["type"] == "text" {
            let t = text.get_or_insert_with(|| el.push_back(txn, XmlTextPrelim::new("")));
            let mut attrs: HashMap<Arc<str>, Any> = HashMap::new();
            for mark in child["marks"].as_array().into_iter().flatten() {
                if let Some(name) = mark["type"].as_str() {
                    let value = mark
                        .get("attrs")
                        .filter(|a| a.is_object())
                        .map_or_else(|| Any::Map(Arc::default()), any);
                    attrs.insert(name.into(), value);
                }
            }
            let at = t.len(txn);
            t.insert_with_attributes(txn, at, child["text"].as_str().unwrap_or(""), attrs);
        } else {
            text = None;
            push_node(txn, &el, child);
        }
    }
}

/// The notes as Markdown: headings, lists, checklists, quotes, code and the
/// marks the editor has.
pub fn to_markdown(doc: &Doc) -> String {
    let txn = doc.transact();
    let Some(fragment) = txn.get_xml_fragment(FIELD) else {
        return String::new();
    };
    let mut out = String::new();
    for child in fragment.children(&txn) {
        block(&txn, &child, "", &mut out);
    }
    let out = out.trim_end();
    if out.is_empty() {
        String::new()
    } else {
        format!("{out}\n")
    }
}

fn attr<T: ReadTxn>(txn: &T, el: &yrs::XmlElementRef, name: &str) -> Option<Out> {
    el.get_attribute(txn, name)
}

fn truthy(v: Option<Out>) -> bool {
    matches!(v, Some(Out::Any(Any::Bool(true))))
        || matches!(&v, Some(Out::Any(Any::String(s))) if &**s == "true")
}

fn number(v: Option<Out>) -> Option<i64> {
    match v {
        Some(Out::Any(Any::Number(Number::Int(n)))) => Some(n),
        Some(Out::Any(Any::Number(Number::Float(n)))) => Some(n as i64),
        Some(Out::Any(Any::String(s))) => s.parse().ok(),
        _ => None,
    }
}

/// One block, each of its lines after `indent`, followed by a blank line.
fn block<T: ReadTxn>(txn: &T, node: &XmlOut, indent: &str, out: &mut String) {
    let XmlOut::Element(el) = node else {
        if let XmlOut::Text(t) = node {
            let s = inline_text(txn, t);
            if !s.is_empty() {
                out.push_str(&format!("{indent}{s}\n\n"));
            }
        }
        return;
    };
    let tag = el.tag().to_string();
    match tag.as_str() {
        "paragraph" => out.push_str(&format!("{indent}{}\n\n", inline(txn, el))),
        "heading" => {
            let level = number(attr(txn, el, "level")).unwrap_or(1).clamp(1, 6) as usize;
            out.push_str(&format!(
                "{indent}{} {}\n\n",
                "#".repeat(level),
                inline(txn, el)
            ));
        }
        "bulletList" | "orderedList" | "taskList" => {
            let mut n = number(attr(txn, el, "start")).unwrap_or(1);
            for item in el.children(txn) {
                let XmlOut::Element(item) = item else {
                    continue;
                };
                let marker = match tag.as_str() {
                    "orderedList" => {
                        n += 1;
                        format!("{}.", n - 1)
                    }
                    "taskList" => {
                        if truthy(attr(txn, &item, "checked")) {
                            "- [x]".into()
                        } else {
                            "- [ ]".into()
                        }
                    }
                    _ => "-".into(),
                };
                list_item(txn, &item, indent, &marker, out);
            }
            out.push('\n');
        }
        "blockquote" => {
            let mut inner = String::new();
            for child in el.children(txn) {
                block(txn, &child, "", &mut inner);
            }
            for line in inner.trim_end().lines() {
                out.push_str(&format!("{indent}> {line}\n"));
            }
            out.push('\n');
        }
        "codeBlock" => {
            let lang = match attr(txn, el, "language") {
                Some(Out::Any(Any::String(s))) => s.to_string(),
                _ => String::new(),
            };
            out.push_str(&format!("{indent}```{lang}\n"));
            for line in plain(txn, el).lines() {
                out.push_str(&format!("{indent}{line}\n"));
            }
            out.push_str(&format!("{indent}```\n\n"));
        }
        "horizontalRule" => out.push_str(&format!("{indent}---\n\n")),
        _ => {
            for child in el.children(txn) {
                block(txn, &child, indent, out);
            }
        }
    }
}

/// A list item: its first paragraph after the marker, the rest under it.
fn list_item<T: ReadTxn>(
    txn: &T,
    item: &yrs::XmlElementRef,
    indent: &str,
    marker: &str,
    out: &mut String,
) {
    let pad = format!("{indent}{}", " ".repeat(marker.len() + 1));
    let mut first = true;
    for child in item.children(txn) {
        match (&child, first) {
            (XmlOut::Element(p), true) if &**p.tag() == "paragraph" => {
                out.push_str(&format!("{indent}{marker} {}\n", inline(txn, p)));
            }
            _ => {
                if first {
                    out.push_str(&format!("{indent}{marker}\n"));
                }
                let mut inner = String::new();
                block(txn, &child, &pad, &mut inner);
                out.push_str(inner.trim_end_matches('\n'));
                out.push('\n');
            }
        }
        first = false;
    }
    if first {
        out.push_str(&format!("{indent}{marker}\n"));
    }
}

/// An element's text alone, without marks or tags (a code block's).
fn plain<T: ReadTxn>(txn: &T, el: &yrs::XmlElementRef) -> String {
    let mut s = String::new();
    for child in el.children(txn) {
        match child {
            XmlOut::Text(t) => {
                for d in t.diff(txn, |_| ()) {
                    if let Out::Any(Any::String(text)) = d.insert {
                        s.push_str(&text);
                    }
                }
            }
            XmlOut::Element(e) => s.push_str(&plain(txn, &e)),
            XmlOut::Fragment(_) => {}
        }
    }
    s
}

/// An element's inline content: its text with marks, and line breaks.
fn inline<T: ReadTxn>(txn: &T, el: &yrs::XmlElementRef) -> String {
    let mut s = String::new();
    for child in el.children(txn) {
        match child {
            XmlOut::Text(t) => s.push_str(&inline_text(txn, &t)),
            XmlOut::Element(e) if &**e.tag() == "hardBreak" => s.push_str("  \n"),
            XmlOut::Element(e) => s.push_str(&inline(txn, &e)),
            XmlOut::Fragment(_) => {}
        }
    }
    s
}

fn inline_text<T: ReadTxn>(txn: &T, t: &yrs::XmlTextRef) -> String {
    let mut s = String::new();
    for Diff {
        insert, attributes, ..
    } in t.diff(txn, |_| ())
    {
        let Out::Any(Any::String(text)) = insert else {
            continue;
        };
        let mut text = text.to_string();
        let has = |k: &str| attributes.as_ref().is_some_and(|a| a.contains_key(k));
        if has("code") {
            text = format!("`{text}`");
        }
        if has("bold") {
            text = format!("**{text}**");
        }
        if has("italic") {
            text = format!("*{text}*");
        }
        if has("strike") {
            text = format!("~~{text}~~");
        }
        if let Some(Any::Map(link)) = attributes.as_ref().and_then(|a| a.get("link"))
            && let Some(Any::String(href)) = link.get("href")
        {
            text = format!("[{text}]({href})");
        }
        s.push_str(&text);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_notes_become_a_document_and_markdown() {
        let notes = json!({ "type": "doc", "content": [
            { "type": "heading", "attrs": { "level": 1 }, "content": [{ "type": "text", "text": "Launch plan" }] },
            { "type": "paragraph", "content": [
                { "type": "text", "text": "Ship " },
                { "type": "text", "text": "friday", "marks": [{ "type": "bold" }] },
                { "type": "text", "text": ", see " },
                { "type": "text", "text": "docs", "marks": [{ "type": "link", "attrs": { "href": "https://x.test" } }] },
            ] },
            { "type": "taskList", "content": [
                { "type": "taskItem", "attrs": { "checked": true }, "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "write the docs" }] }] },
                { "type": "taskItem", "attrs": { "checked": false }, "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "ship it" }] }] },
            ] },
            { "type": "orderedList", "attrs": { "start": 1 }, "content": [
                { "type": "listItem", "content": [
                    { "type": "paragraph", "content": [{ "type": "text", "text": "one" }] },
                    { "type": "bulletList", "content": [
                        { "type": "listItem", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "nested" }] }] },
                    ] },
                ] },
                { "type": "listItem", "content": [{ "type": "paragraph", "content": [{ "type": "text", "text": "two" }] }] },
            ] },
            { "type": "codeBlock", "attrs": { "language": "sh" }, "content": [{ "type": "text", "text": "just check" }] },
        ] });
        let doc = from_prosemirror(&notes);
        assert_eq!(
            to_markdown(&doc),
            "# Launch plan\n\nShip **friday**, see [docs](https://x.test)\n\n- [x] write the docs\n- [ ] ship it\n\n\
             1. one\n   - nested\n2. two\n\n```sh\njust check\n```\n"
        );
    }

    #[test]
    fn empty_notes_are_empty() {
        assert_eq!(to_markdown(&Doc::new()), "");
        assert_eq!(
            to_markdown(&from_prosemirror(&json!({ "type": "doc", "content": [] }))),
            ""
        );
    }
}
