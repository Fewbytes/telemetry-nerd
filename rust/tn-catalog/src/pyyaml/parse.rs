//! PyYAML's `Parser` (yaml/parser.py), state for state: tokens to events.

use tn_model::pyjson::repr_str;

use super::LoadError;
use super::scan::{DirValue, Scanner, Tok};

#[derive(Clone, Debug)]
pub enum Ev {
    StreamStart,
    StreamEnd,
    DocStart,
    DocEnd,
    Alias(String),
    Scalar {
        anchor: Option<String>,
        tag: Option<String>,
        implicit: (bool, bool),
        value: String,
    },
    SeqStart {
        anchor: Option<String>,
        tag: Option<String>,
    },
    SeqEnd,
    MapStart {
        anchor: Option<String>,
        tag: Option<String>,
    },
    MapEnd,
}

#[derive(Clone, Copy, Debug)]
enum St {
    StreamStart,
    ImplicitDocumentStart,
    DocumentStart,
    DocumentEnd,
    DocumentContent,
    BlockNode,
    BlockSequenceFirstEntry,
    BlockSequenceEntry,
    IndentlessSequenceEntry,
    BlockMappingFirstKey,
    BlockMappingKey,
    BlockMappingValue,
    FlowSequenceFirstEntry,
    FlowSequenceEntry,
    FlowSequenceEntryMappingKey,
    FlowSequenceEntryMappingValue,
    FlowSequenceEntryMappingEnd,
    FlowMappingFirstKey,
    FlowMappingKey,
    FlowMappingValue,
    FlowMappingEmptyValue,
}

fn default_tags() -> Vec<(String, String)> {
    vec![("!".into(), "!".into()), ("!!".into(), "tag:yaml.org,2002:".into())]
}

fn perr(context: Option<&str>, problem: String) -> LoadError {
    LoadError::Yaml(context.map(String::from).unwrap_or(problem))
}

pub struct Parser {
    s: Scanner,
    current: Option<Ev>,
    states: Vec<St>,
    state: Option<St>,
    tag_handles: Vec<(String, String)>,
}

impl Parser {
    pub fn new(s: Scanner) -> Parser {
        Parser {
            s,
            current: None,
            states: vec![],
            state: Some(St::StreamStart),
            tag_handles: vec![],
        }
    }

    fn fill(&mut self) -> Result<(), LoadError> {
        if self.current.is_none()
            && let Some(st) = self.state
        {
            self.current = Some(self.run(st)?);
        }
        Ok(())
    }

    pub fn peek_event(&mut self) -> Result<Option<&Ev>, LoadError> {
        self.fill()?;
        Ok(self.current.as_ref())
    }

    pub fn get_event(&mut self) -> Result<Option<Ev>, LoadError> {
        self.fill()?;
        Ok(self.current.take())
    }

    // tokens ---------------------------------------------------------------------------------

    fn check(&mut self, f: impl Fn(&Tok) -> bool) -> Result<bool, LoadError> {
        Ok(self.s.peek_token()?.is_some_and(f))
    }

    fn peek_id(&mut self) -> Result<String, LoadError> {
        Ok(repr_str(self.s.peek_token()?.map_or("None", Tok::id)))
    }

    fn get(&mut self) -> Result<Option<Tok>, LoadError> {
        self.s.get_token()
    }

    fn pop_state(&mut self) {
        self.state = self.states.pop();
    }

    fn empty_scalar() -> Ev {
        Ev::Scalar {
            anchor: None,
            tag: None,
            implicit: (true, false),
            value: String::new(),
        }
    }

    fn run(&mut self, st: St) -> Result<Ev, LoadError> {
        match st {
            St::StreamStart => {
                self.get()?;
                self.state = Some(St::ImplicitDocumentStart);
                Ok(Ev::StreamStart)
            }
            St::ImplicitDocumentStart => {
                if !self.check(|t| matches!(t, Tok::Directive(..) | Tok::DocStart | Tok::StreamEnd))? {
                    self.tag_handles = default_tags();
                    self.states.push(St::DocumentEnd);
                    self.state = Some(St::BlockNode);
                    Ok(Ev::DocStart)
                } else {
                    self.run(St::DocumentStart)
                }
            }
            St::DocumentStart => {
                while self.check(|t| matches!(t, Tok::DocEnd))? {
                    self.get()?;
                }
                if !self.check(|t| matches!(t, Tok::StreamEnd))? {
                    self.process_directives()?;
                    if !self.check(|t| matches!(t, Tok::DocStart))? {
                        let id = self.peek_id()?;
                        return Err(perr(None, format!("expected '<document start>', but found {id}")));
                    }
                    self.get()?;
                    self.states.push(St::DocumentEnd);
                    self.state = Some(St::DocumentContent);
                    Ok(Ev::DocStart)
                } else {
                    self.get()?;
                    self.state = None;
                    Ok(Ev::StreamEnd)
                }
            }
            St::DocumentEnd => {
                if self.check(|t| matches!(t, Tok::DocEnd))? {
                    self.get()?;
                }
                self.state = Some(St::DocumentStart);
                Ok(Ev::DocEnd)
            }
            St::DocumentContent => {
                if self.check(|t| matches!(t, Tok::Directive(..) | Tok::DocStart | Tok::DocEnd | Tok::StreamEnd))? {
                    self.pop_state();
                    Ok(Self::empty_scalar())
                } else {
                    self.parse_node(true, false)
                }
            }
            St::BlockNode => self.parse_node(true, false),
            St::BlockSequenceFirstEntry => {
                self.get()?;
                self.run(St::BlockSequenceEntry)
            }
            St::BlockSequenceEntry => {
                if self.check(|t| matches!(t, Tok::BlockEntry))? {
                    self.get()?;
                    if !self.check(|t| matches!(t, Tok::BlockEntry | Tok::BlockEnd))? {
                        self.states.push(St::BlockSequenceEntry);
                        return self.parse_node(true, false);
                    }
                    self.state = Some(St::BlockSequenceEntry);
                    return Ok(Self::empty_scalar());
                }
                if !self.check(|t| matches!(t, Tok::BlockEnd))? {
                    let id = self.peek_id()?;
                    return Err(perr(
                        Some("while parsing a block collection"),
                        format!("expected <block end>, but found {id}"),
                    ));
                }
                self.get()?;
                self.pop_state();
                Ok(Ev::SeqEnd)
            }
            St::IndentlessSequenceEntry => {
                if self.check(|t| matches!(t, Tok::BlockEntry))? {
                    self.get()?;
                    if !self.check(|t| matches!(t, Tok::BlockEntry | Tok::Key | Tok::Value | Tok::BlockEnd))? {
                        self.states.push(St::IndentlessSequenceEntry);
                        return self.parse_node(true, false);
                    }
                    self.state = Some(St::IndentlessSequenceEntry);
                    return Ok(Self::empty_scalar());
                }
                self.pop_state();
                Ok(Ev::SeqEnd)
            }
            St::BlockMappingFirstKey => {
                self.get()?;
                self.run(St::BlockMappingKey)
            }
            St::BlockMappingKey => {
                if self.check(|t| matches!(t, Tok::Key))? {
                    self.get()?;
                    if !self.check(|t| matches!(t, Tok::Key | Tok::Value | Tok::BlockEnd))? {
                        self.states.push(St::BlockMappingValue);
                        return self.parse_node(true, true);
                    }
                    self.state = Some(St::BlockMappingValue);
                    return Ok(Self::empty_scalar());
                }
                if !self.check(|t| matches!(t, Tok::BlockEnd))? {
                    let id = self.peek_id()?;
                    return Err(perr(
                        Some("while parsing a block mapping"),
                        format!("expected <block end>, but found {id}"),
                    ));
                }
                self.get()?;
                self.pop_state();
                Ok(Ev::MapEnd)
            }
            St::BlockMappingValue => {
                if self.check(|t| matches!(t, Tok::Value))? {
                    self.get()?;
                    if !self.check(|t| matches!(t, Tok::Key | Tok::Value | Tok::BlockEnd))? {
                        self.states.push(St::BlockMappingKey);
                        return self.parse_node(true, true);
                    }
                    self.state = Some(St::BlockMappingKey);
                    return Ok(Self::empty_scalar());
                }
                self.state = Some(St::BlockMappingKey);
                self.s.peek_token()?;
                Ok(Self::empty_scalar())
            }
            St::FlowSequenceFirstEntry => {
                self.get()?;
                self.flow_sequence_entry(true)
            }
            St::FlowSequenceEntry => self.flow_sequence_entry(false),
            St::FlowSequenceEntryMappingKey => {
                self.get()?;
                if !self.check(|t| matches!(t, Tok::Value | Tok::FlowEntry | Tok::FlowSeqEnd))? {
                    self.states.push(St::FlowSequenceEntryMappingValue);
                    return self.parse_node(false, false);
                }
                self.state = Some(St::FlowSequenceEntryMappingValue);
                Ok(Self::empty_scalar())
            }
            St::FlowSequenceEntryMappingValue => {
                if self.check(|t| matches!(t, Tok::Value))? {
                    self.get()?;
                    if !self.check(|t| matches!(t, Tok::FlowEntry | Tok::FlowSeqEnd))? {
                        self.states.push(St::FlowSequenceEntryMappingEnd);
                        return self.parse_node(false, false);
                    }
                    self.state = Some(St::FlowSequenceEntryMappingEnd);
                    return Ok(Self::empty_scalar());
                }
                self.state = Some(St::FlowSequenceEntryMappingEnd);
                self.s.peek_token()?;
                Ok(Self::empty_scalar())
            }
            St::FlowSequenceEntryMappingEnd => {
                self.state = Some(St::FlowSequenceEntry);
                self.s.peek_token()?;
                Ok(Ev::MapEnd)
            }
            St::FlowMappingFirstKey => {
                self.get()?;
                self.flow_mapping_key(true)
            }
            St::FlowMappingKey => self.flow_mapping_key(false),
            St::FlowMappingValue => {
                if self.check(|t| matches!(t, Tok::Value))? {
                    self.get()?;
                    if !self.check(|t| matches!(t, Tok::FlowEntry | Tok::FlowMapEnd))? {
                        self.states.push(St::FlowMappingKey);
                        return self.parse_node(false, false);
                    }
                    self.state = Some(St::FlowMappingKey);
                    return Ok(Self::empty_scalar());
                }
                self.state = Some(St::FlowMappingKey);
                self.s.peek_token()?;
                Ok(Self::empty_scalar())
            }
            St::FlowMappingEmptyValue => {
                self.state = Some(St::FlowMappingKey);
                self.s.peek_token()?;
                Ok(Self::empty_scalar())
            }
        }
    }

    fn flow_sequence_entry(&mut self, first: bool) -> Result<Ev, LoadError> {
        if !self.check(|t| matches!(t, Tok::FlowSeqEnd))? {
            if !first {
                if self.check(|t| matches!(t, Tok::FlowEntry))? {
                    self.get()?;
                } else {
                    let id = self.peek_id()?;
                    return Err(perr(
                        Some("while parsing a flow sequence"),
                        format!("expected ',' or ']', but got {id}"),
                    ));
                }
            }
            if self.check(|t| matches!(t, Tok::Key))? {
                self.state = Some(St::FlowSequenceEntryMappingKey);
                return Ok(Ev::MapStart {
                    anchor: None,
                    tag: None,
                });
            } else if !self.check(|t| matches!(t, Tok::FlowSeqEnd))? {
                self.states.push(St::FlowSequenceEntry);
                return self.parse_node(false, false);
            }
        }
        self.get()?;
        self.pop_state();
        Ok(Ev::SeqEnd)
    }

    fn flow_mapping_key(&mut self, first: bool) -> Result<Ev, LoadError> {
        if !self.check(|t| matches!(t, Tok::FlowMapEnd))? {
            if !first {
                if self.check(|t| matches!(t, Tok::FlowEntry))? {
                    self.get()?;
                } else {
                    let id = self.peek_id()?;
                    return Err(perr(
                        Some("while parsing a flow mapping"),
                        format!("expected ',' or '}}', but got {id}"),
                    ));
                }
            }
            if self.check(|t| matches!(t, Tok::Key))? {
                self.get()?;
                if !self.check(|t| matches!(t, Tok::Value | Tok::FlowEntry | Tok::FlowMapEnd))? {
                    self.states.push(St::FlowMappingValue);
                    return self.parse_node(false, false);
                }
                self.state = Some(St::FlowMappingValue);
                return Ok(Self::empty_scalar());
            } else if !self.check(|t| matches!(t, Tok::FlowMapEnd))? {
                self.states.push(St::FlowMappingEmptyValue);
                return self.parse_node(false, false);
            }
        }
        self.get()?;
        self.pop_state();
        Ok(Ev::MapEnd)
    }

    fn process_directives(&mut self) -> Result<(), LoadError> {
        let mut version_seen = false;
        self.tag_handles = vec![];
        while self.check(|t| matches!(t, Tok::Directive(..)))? {
            let Some(Tok::Directive(name, value)) = self.get()? else {
                unreachable!()
            };
            if name == "YAML" {
                if version_seen {
                    return Err(perr(None, "found duplicate YAML directive".into()));
                }
                if value != DirValue::Yaml(true) {
                    return Err(perr(
                        None,
                        "found incompatible YAML document (version 1.* is required)".into(),
                    ));
                }
                version_seen = true;
            } else if name == "TAG"
                && let DirValue::Tag(handle, prefix) = value
            {
                if self.tag_handles.iter().any(|(h, _)| *h == handle) {
                    return Err(perr(None, format!("duplicate tag handle {}", repr_str(&handle))));
                }
                self.tag_handles.push((handle, prefix));
            }
        }
        for (k, v) in default_tags() {
            if !self.tag_handles.iter().any(|(h, _)| *h == k) {
                self.tag_handles.push((k, v));
            }
        }
        Ok(())
    }

    fn parse_node(&mut self, block: bool, indentless_sequence: bool) -> Result<Ev, LoadError> {
        if self.check(|t| matches!(t, Tok::Alias(_)))? {
            let Some(Tok::Alias(a)) = self.get()? else {
                unreachable!()
            };
            self.pop_state();
            return Ok(Ev::Alias(a));
        }
        let mut anchor = None;
        let mut tag: Option<(Option<String>, String)> = None;
        if self.check(|t| matches!(t, Tok::Anchor(_)))? {
            if let Some(Tok::Anchor(a)) = self.get()? {
                anchor = Some(a);
            }
            if self.check(|t| matches!(t, Tok::Tag(..)))?
                && let Some(Tok::Tag(h, s)) = self.get()?
            {
                tag = Some((h, s));
            }
        } else if self.check(|t| matches!(t, Tok::Tag(..)))? {
            if let Some(Tok::Tag(h, s)) = self.get()? {
                tag = Some((h, s));
            }
            if self.check(|t| matches!(t, Tok::Anchor(_)))?
                && let Some(Tok::Anchor(a)) = self.get()?
            {
                anchor = Some(a);
            }
        }
        let tag: Option<String> = match tag {
            None => None,
            Some((Some(handle), suffix)) => match self.tag_handles.iter().find(|(h, _)| *h == handle) {
                None => {
                    return Err(perr(
                        Some("while parsing a node"),
                        format!("found undefined tag handle {}", repr_str(&handle)),
                    ));
                }
                Some((_, prefix)) => Some(format!("{prefix}{suffix}")),
            },
            Some((None, suffix)) => Some(suffix),
        };
        let implicit = tag.is_none() || tag.as_deref() == Some("!");
        if indentless_sequence && self.check(|t| matches!(t, Tok::BlockEntry))? {
            self.state = Some(St::IndentlessSequenceEntry);
            return Ok(Ev::SeqStart { anchor, tag });
        }
        if self.check(|t| matches!(t, Tok::Scalar { .. }))? {
            let Some(Tok::Scalar { value, plain }) = self.get()? else {
                unreachable!()
            };
            let implicit = if (plain && tag.is_none()) || tag.as_deref() == Some("!") {
                (true, false)
            } else if tag.is_none() {
                (false, true)
            } else {
                (false, false)
            };
            self.pop_state();
            return Ok(Ev::Scalar {
                anchor,
                tag,
                implicit,
                value,
            });
        }
        if self.check(|t| matches!(t, Tok::FlowSeqStart))? {
            self.state = Some(St::FlowSequenceFirstEntry);
            return Ok(Ev::SeqStart { anchor, tag });
        }
        if self.check(|t| matches!(t, Tok::FlowMapStart))? {
            self.state = Some(St::FlowMappingFirstKey);
            return Ok(Ev::MapStart { anchor, tag });
        }
        if block && self.check(|t| matches!(t, Tok::BlockSeqStart))? {
            self.state = Some(St::BlockSequenceFirstEntry);
            return Ok(Ev::SeqStart { anchor, tag });
        }
        if block && self.check(|t| matches!(t, Tok::BlockMapStart))? {
            self.state = Some(St::BlockMappingFirstKey);
            return Ok(Ev::MapStart { anchor, tag });
        }
        if anchor.is_some() || tag.is_some() {
            self.pop_state();
            return Ok(Ev::Scalar {
                anchor,
                tag,
                implicit: (implicit, false),
                value: String::new(),
            });
        }
        let node = if block { "block" } else { "flow" };
        let id = self.peek_id()?;
        Err(perr(
            Some(&format!("while parsing a {node} node")),
            format!("expected the node content, but found {id}"),
        ))
    }
}
