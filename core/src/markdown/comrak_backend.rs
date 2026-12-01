//! Native Comrak AST traversal and Typst emitter.
//!
//! This deliberately does not use Comrak's HTML formatter: HTML fallback would
//! leak HTML into Typst and the formatter macro's fallback is not appropriate
//! for this output format. Nodes are visited directly and emitted as Typst.

use comrak::arena_tree::Node;
use comrak::nodes::{AlertType, Ast, ListType, NodeValue, TableAlignment};
use comrak::{Arena, Options, parse_document};
use std::cell::RefCell;

use super::{Element, MarkdownTable, escape_string, is_raw_typst, is_typst_special, raw_inline};

pub(super) fn to_elements(markdown: &str) -> (Vec<Element>, bool) {
    let arena = Arena::new();
    let mut options = Options::default();
    options.extension.table = true;
    options.extension.tasklist = true;
    options.extension.strikethrough = true;
    options.extension.superscript = true;
    options.extension.subscript = true;
    options.extension.alerts = true;
    options.parse.smart = true;
    let root = parse_document(&arena, markdown, &options);
    let mut emitter = Emitter::default();
    emitter.children(root);
    emitter.finish()
}

#[derive(Default)]
struct Emitter {
    out: String,
    elements: Vec<Element>,
    list_stack: Vec<ListState>,
    blockquote_depth: usize,
    has_alerts: bool,
    table: Option<Table>,
    row: Vec<String>,
    cell: Option<String>,
}

#[derive(Clone, Copy)]
struct ListState {
    ordered: bool,
    start: usize,
}

struct Table {
    alignments: Vec<TableAlignment>,
    header: Vec<Vec<String>>,
    rows: Vec<Vec<String>>,
    data: Vec<Vec<String>>,
    inline: bool,
}

impl Emitter {
    fn children<'a>(&mut self, node: &'a Node<'a, RefCell<Ast>>) {
        for child in node.children() {
            self.node(child);
        }
    }

    fn target(&mut self) -> &mut String {
        self.cell.as_mut().unwrap_or(&mut self.out)
    }

    fn write(&mut self, text: &str) {
        self.target().push_str(text);
    }

    fn escaped(&mut self, text: &str) {
        let target = self.target();
        for ch in text.chars() {
            if is_typst_special(ch) {
                target.push('\\');
            }
            target.push(if ch == '\n' { ' ' } else { ch });
        }
    }

    fn line_break(&mut self) {
        if !self.target().ends_with('\n') {
            self.write("\n");
        }
    }

    fn newline(&mut self) {
        if self.table.is_some() {
            self.write(" ");
        } else if self.list_stack.is_empty() {
            self.write("\n\n");
        } else {
            self.write("\n");
        }
    }

    fn node<'a>(&mut self, node: &'a Node<'a, RefCell<Ast>>) {
        match &node.data.borrow().value {
            NodeValue::Document | NodeValue::FrontMatter(_) => self.children(node),
            NodeValue::Paragraph => {
                self.children(node);
                self.newline();
            }
            NodeValue::Heading(heading) => {
                self.write("\n");
                self.write(&"=".repeat(usize::from(heading.level)));
                self.write(" ");
                self.children(node);
                self.write("\n\n");
            }
            NodeValue::Text(text) => self.escaped(text),
            NodeValue::Code(code) => self.write(&raw_inline(&code.literal.replace('\n', " "))),
            NodeValue::SoftBreak => self.write(" "),
            NodeValue::LineBreak => self.write("\\\n"),
            NodeValue::ThematicBreak => {
                self.write("\n#line(length: 100%, stroke: 0.75pt + luma(185))\n\n");
            }
            NodeValue::Emph => self.wrapped(node, "#emph["),
            NodeValue::Strong => self.wrapped(node, "#strong["),
            NodeValue::Strikethrough => self.wrapped(node, "#strike["),
            NodeValue::Superscript => self.wrapped(node, "#super["),
            NodeValue::Subscript => self.wrapped(node, "#sub["),
            NodeValue::Link(link) => {
                if link.url.is_empty() {
                    self.children(node);
                } else {
                    self.write("#link(\"");
                    self.write(&escape_string(&link.url));
                    self.write("\")[");
                    self.children(node);
                    self.write("]");
                }
            }
            NodeValue::Image(link) => {
                self.write("#image(\"");
                self.write(&escape_string(&link.url));
                self.write("\"");
                let alt = plain_text(node).trim().to_owned();
                if !alt.is_empty() {
                    self.write(", alt: \"");
                    self.write(&escape_string(&alt));
                    self.write("\"");
                }
                self.write(")");
            }
            NodeValue::BlockQuote => {
                self.blockquote_depth += 1;
                self.write("\n#quote(block: true)[\n");
                self.children(node);
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                self.write("\n]\n\n");
            }
            NodeValue::Alert(alert) => {
                self.has_alerts = true;
                self.blockquote_depth += 1;
                self.write("\n#_tome_md_github_alert(\"");
                self.write(alert_name(alert.alert_type));
                self.write("\")[\n");
                self.children(node);
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                self.write("\n]\n\n");
            }
            NodeValue::List(list) => {
                let state = ListState {
                    ordered: list.list_type == ListType::Ordered,
                    start: list.start,
                };
                self.list_stack.push(state);
                self.line_break();
                if state.ordered && state.start != 1 {
                    let indent = self.list_indent();
                    self.write(&format!("{indent}#set enum(start: {})\n", state.start));
                }
                self.children(node);
                if let Some(state) = self.list_stack.pop()
                    && state.ordered
                    && state.start != 1
                {
                    let restore = self.list_stack.last().map_or(1, |parent| parent.start);
                    let indent = self.list_indent();
                    self.write(&format!("{indent}#set enum(start: {restore})\n"));
                }
                if self.list_stack.is_empty() {
                    self.line_break();
                }
            }
            NodeValue::Item(_) | NodeValue::TaskItem(_) => {
                self.line_break();
                let indent = self.list_indent();
                self.write(&indent);
                let ordered = self.list_stack.last().is_some_and(|state| state.ordered);
                self.write(if ordered { "+ " } else { "- " });
                if let NodeValue::TaskItem(checked) = &node.data.borrow().value {
                    self.write(if checked.is_some() { "☑ " } else { "☐ " });
                }
                self.children(node);
                self.line_break();
            }
            NodeValue::CodeBlock(code) => {
                let lang = code.info.trim().to_owned();
                let body = code.literal.strip_suffix('\n').unwrap_or(&code.literal);
                if is_raw_typst(&lang) {
                    self.line_break();
                    self.write(body);
                    self.write("\n\n");
                } else {
                    let fence = code_fence(&code.literal);
                    self.write(&format!("\n{fence}{lang}\n{body}\n{fence}\n\n"));
                }
            }
            NodeValue::Table(table) => {
                let inline = self.blockquote_depth > 0;
                if !inline && !self.out.is_empty() {
                    self.elements
                        .push(Element::Content(std::mem::take(&mut self.out)));
                }
                self.table = Some(Table {
                    alignments: table.alignments.clone(),
                    header: Vec::new(),
                    rows: Vec::new(),
                    data: table_data(node),
                    inline,
                });
                self.children(node);
                self.finish_table();
            }
            NodeValue::TableRow(header) => {
                self.row.clear();
                self.children(node);
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut self.row);
                    if *header {
                        table.header.push(row);
                    } else {
                        table.rows.push(row);
                    }
                }
            }
            NodeValue::TableCell => {
                self.cell = Some(String::new());
                self.children(node);
                if let Some(cell) = self.cell.take() {
                    self.row.push(cell);
                }
            }
            NodeValue::HtmlInline(html) => match html.as_str() {
                "<sup>" => self.write("#super["),
                "</sup>" => self.write("]"),
                "<sub>" => self.write("#sub["),
                "</sub>" => self.write("]"),
                _ => {}
            },
            // Unsupported HTML and extensions are intentionally omitted, as
            // they are in the Pulldown emitter; never serialize them as HTML.
            _ => tracing::debug!(
                target: "tome_md",
                node = ?node.data.borrow().value,
                "omitting unsupported Comrak AST node"
            ),
        }
    }

    fn wrapped<'a>(&mut self, node: &'a Node<'a, RefCell<Ast>>, prefix: &str) {
        self.write(prefix);
        self.children(node);
        self.write("]");
    }

    fn list_indent(&self) -> String {
        "  ".repeat(self.list_stack.len().saturating_sub(1))
    }

    fn finish_table(&mut self) {
        let Some(table) = self.table.take() else {
            return;
        };
        let columns = table
            .header
            .iter()
            .chain(table.rows.iter())
            .map(Vec::len)
            .max()
            .unwrap_or(0)
            .max(table.alignments.len())
            .max(1);
        self.write("\n#table(\n");
        self.write(&format!("  columns: {columns},\n"));
        let alignments = (0..columns)
            .map(|index| match table.alignments.get(index) {
                None | Some(TableAlignment::None) | Some(TableAlignment::Left) => "left",
                Some(TableAlignment::Center) => "center",
                Some(TableAlignment::Right) => "right",
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.write(&format!("  align: ({alignments}),\n"));
        if !table.header.is_empty() {
            self.write("  table.header(");
            for row in &table.header {
                for cell in row {
                    self.write(&format!("[{}], ", cell.trim()));
                }
            }
            self.write("),\n");
        }
        for row in &table.rows {
            self.write("  ");
            for cell in row {
                self.write(&format!("[{}], ", cell.trim()));
            }
            self.write("\n");
        }
        self.write(")\n\n");
        let data = MarkdownTable { rows: table.data };
        if !table.inline {
            self.elements.push(Element::Table {
                content: std::mem::take(&mut self.out),
                data,
            });
        }
    }

    fn finish(mut self) -> (Vec<Element>, bool) {
        if !self.out.is_empty() {
            self.elements.push(Element::Content(self.out));
        }
        (self.elements, self.has_alerts)
    }
}

fn alert_name(kind: AlertType) -> &'static str {
    match kind {
        AlertType::Note => "note",
        AlertType::Tip => "tip",
        AlertType::Important => "important",
        AlertType::Warning => "warning",
        AlertType::Caution => "caution",
    }
}

fn plain_text<'a>(node: &'a Node<'a, RefCell<Ast>>) -> String {
    let mut text = String::new();
    for child in node.children() {
        match &child.data.borrow().value {
            NodeValue::Text(value) => text.push_str(value),
            NodeValue::Code(value) => text.push_str(&value.literal),
            NodeValue::SoftBreak | NodeValue::LineBreak => text.push(' '),
            _ => text.push_str(&plain_text(child)),
        }
    }
    text
}

fn table_data<'a>(node: &'a Node<'a, RefCell<Ast>>) -> Vec<Vec<String>> {
    node.children()
        .map(|row| {
            row.children()
                .map(|cell| normalize_cell(&plain_text(cell)))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
}

fn normalize_cell(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn code_fence(text: &str) -> String {
    let longest = text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}
