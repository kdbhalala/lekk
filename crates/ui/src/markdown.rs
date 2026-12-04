//! Chat markdown to a flat list of blocks. Pure, no GUI code. Links keep only their text.

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Level 1 to 6.
    Heading(u8, Vec<Span>),
    Para(Vec<Span>),
    /// `marker` is "•" or "3.". `depth` starts at 0.
    Item {
        marker: String,
        depth: usize,
        spans: Vec<Span>,
    },
    Code(String),
}

pub fn parse(md: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut spans: Vec<Span> = Vec::new();
    let (mut bold, mut italic) = (0u32, 0u32);
    // One entry per open list: the next number, or None for bullets.
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut item: Option<String> = None;
    let mut code: Option<String> = None;
    let push = |text: &str, code: bool, spans: &mut Vec<Span>, bold: u32, italic: u32| {
        let (bold, italic) = (bold > 0, italic > 0);
        match spans.last_mut() {
            Some(s) if (s.bold, s.italic, s.code) == (bold, italic, code) => s.text.push_str(text),
            _ => spans.push(Span {
                text: text.into(),
                bold,
                italic,
                code,
            }),
        }
    };
    // Close the text gathered so far into a paragraph or list item.
    let flush = |spans: &mut Vec<Span>,
                 item: &mut Option<String>,
                 lists: &[Option<u64>],
                 blocks: &mut Vec<Block>| {
        if spans.is_empty() && item.is_none() {
            return;
        }
        let spans = std::mem::take(spans);
        blocks.push(match item.take() {
            Some(marker) => Block::Item {
                marker,
                depth: lists.len().saturating_sub(1),
                spans,
            },
            None => Block::Para(spans),
        });
    };
    for ev in Parser::new_ext(md, Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => {
                flush(&mut spans, &mut item, &lists, &mut blocks);
                code = Some(String::new());
            }
            Event::End(TagEnd::CodeBlock) => {
                let text = code.take().unwrap_or_default();
                blocks.push(Block::Code(text.trim_end_matches('\n').into()));
            }
            Event::Text(t) if code.is_some() => code.as_mut().unwrap().push_str(&t),
            Event::Text(t) => push(&t, false, &mut spans, bold, italic),
            Event::Code(t) => push(&t, true, &mut spans, bold, italic),
            Event::SoftBreak | Event::HardBreak => push(" ", false, &mut spans, bold, italic),
            Event::Start(Tag::Strong) => bold += 1,
            Event::End(TagEnd::Strong) => bold = bold.saturating_sub(1),
            Event::Start(Tag::Emphasis) => italic += 1,
            Event::End(TagEnd::Emphasis) => italic = italic.saturating_sub(1),
            Event::Start(Tag::List(start)) => {
                flush(&mut spans, &mut item, &lists, &mut blocks);
                lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                flush(&mut spans, &mut item, &lists, &mut blocks);
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                flush(&mut spans, &mut item, &lists, &mut blocks);
                item = Some(match lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ => "•".into(),
                });
            }
            Event::End(TagEnd::Item | TagEnd::Paragraph | TagEnd::BlockQuote(_)) => {
                flush(&mut spans, &mut item, &lists, &mut blocks)
            }
            Event::End(TagEnd::Heading(level)) => {
                let level = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                blocks.push(Block::Heading(level, std::mem::take(&mut spans)));
            }
            // Raw HTML shows as typed; images and rules add nothing in a chat list.
            Event::Html(t) | Event::InlineHtml(t) => push(&t, false, &mut spans, bold, italic),
            _ => {}
        }
    }
    flush(&mut spans, &mut item, &lists, &mut blocks);
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, bold: bool, italic: bool, code: bool) -> Span {
        Span {
            text: text.into(),
            bold,
            italic,
            code,
        }
    }

    #[test]
    fn parses_blocks_and_inline_styles() {
        let md = "# Title\n\nSome **bold** and *it* with `x` and [a link](http://e.x).\n\n- one\n- two\n  1. nested\n\n3. three\n4. four\n\n```rust\nfn main() {}\n```\n";
        assert_eq!(
            parse(md),
            vec![
                Block::Heading(1, vec![span("Title", false, false, false)]),
                Block::Para(vec![
                    span("Some ", false, false, false),
                    span("bold", true, false, false),
                    span(" and ", false, false, false),
                    span("it", false, true, false),
                    span(" with ", false, false, false),
                    span("x", false, false, true),
                    span(" and a link.", false, false, false),
                ]),
                Block::Item {
                    marker: "•".into(),
                    depth: 0,
                    spans: vec![span("one", false, false, false)]
                },
                Block::Item {
                    marker: "•".into(),
                    depth: 0,
                    spans: vec![span("two", false, false, false)]
                },
                Block::Item {
                    marker: "1.".into(),
                    depth: 1,
                    spans: vec![span("nested", false, false, false)]
                },
                Block::Item {
                    marker: "3.".into(),
                    depth: 0,
                    spans: vec![span("three", false, false, false)]
                },
                Block::Item {
                    marker: "4.".into(),
                    depth: 0,
                    spans: vec![span("four", false, false, false)]
                },
                Block::Code("fn main() {}".into()),
            ]
        );
    }

    #[test]
    fn unclosed_fence_keeps_its_text() {
        assert_eq!(
            parse("```\nlet a = 1;"),
            vec![Block::Code("let a = 1;".into())]
        );
    }
}
