import React from "react";

const KEYWORDS = new Set([
  // Rust / TS / JS / Python / Go common keywords
  "fn",
  "pub",
  "let",
  "mut",
  "const",
  "static",
  "struct",
  "enum",
  "impl",
  "trait",
  "type",
  "use",
  "mod",
  "crate",
  "match",
  "if",
  "else",
  "for",
  "while",
  "loop",
  "in",
  "return",
  "break",
  "continue",
  "async",
  "await",
  "move",
  "ref",
  "where",
  "self",
  "Self",
  "true",
  "false",
  "None",
  "Some",
  "Ok",
  "Err",
  "function",
  "export",
  "import",
  "from",
  "default",
  "interface",
  "class",
  "extends",
  "implements",
  "new",
  "try",
  "catch",
  "finally",
  "throw",
  "void",
  "null",
  "undefined",
  "def",
  "elif",
  "pass",
  "with",
  "as",
  "yield",
  "lambda",
  "SELECT",
  "FROM",
  "WHERE",
  "INSERT",
  "UPDATE",
  "DELETE",
  "CREATE",
  "TABLE",
]);

const TOKEN_RE =
  /(\/\/.*$|#.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b\d+(?:\.\d+)?\b|\b[A-Z][A-Za-z0-9_]*\b|\b[A-Za-z_][A-Za-z0-9_]*\b)/gm;

/**
 * Lightweight zero-dependency code line highlighter for the dark Spotlight code canvas.
 */
export function highlightCodeLine(text: string, filePath?: string): React.ReactNode {
  if (!text) {
    return " ";
  }
  const lower = (filePath ?? "").toLowerCase();
  const hashCommentLang =
    lower.endsWith(".py") ||
    lower.endsWith(".toml") ||
    lower.endsWith(".yml") ||
    lower.endsWith(".yaml") ||
    lower.endsWith(".sh") ||
    lower.endsWith("makefile") ||
    lower.endsWith(".env") ||
    lower.includes(".env.");

  const nodes: React.ReactNode[] = [];
  let lastIndex = 0;
  TOKEN_RE.lastIndex = 0;

  let match: RegExpExecArray | null;
  let keyIdx = 0;
  while ((match = TOKEN_RE.exec(text)) !== null) {
    const start = match.index;
    const token = match[0];

    if (token.startsWith("#") && !hashCommentLang) {
      // In Rust/TS, `#` starts attributes like `#[derive(...)]`, not full-line comments
      continue;
    }

    if (start > lastIndex) {
      nodes.push(text.slice(lastIndex, start));
    }

    let cls = "";
    if (token.startsWith("//") || (token.startsWith("#") && hashCommentLang)) {
      cls = "tok-comment";
    } else if (token.startsWith('"') || token.startsWith("'") || token.startsWith("`")) {
      cls = "tok-string";
    } else if (/^\d/.test(token)) {
      cls = "tok-number";
    } else if (KEYWORDS.has(token)) {
      cls = "tok-keyword";
    } else if (/^[A-Z][A-Za-z0-9_]*$/.test(token)) {
      cls = "tok-type";
    }

    if (cls) {
      nodes.push(
        React.createElement("span", { key: keyIdx++, className: cls }, token),
      );
    } else {
      nodes.push(token);
    }
    lastIndex = start + token.length;
  }

  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }
  return nodes.length > 0 ? nodes : text;
}
