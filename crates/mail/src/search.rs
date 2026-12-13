use crate::Error;

const MAX_BYTES: usize = 512;
const MAX_TERMS: usize = 24;

/// A condition in a mailbox search. All terms in a query must match the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Term {
    /// Match the From, To, Subject, or Body field.
    Any(String),
    /// Match the From field.
    From(String),
    /// Match the To field.
    To(String),
    /// Match the Subject field.
    Subject(String),
    /// Match the message body on the server.
    Body(String),
    /// Require the message to be unread when true, or read when false.
    Unread(bool),
    /// Require the message to be starred when true, or unstarred when false.
    Starred(bool),
}

/// Parse the mail search syntax. Quotes keep a phrase together, including while it is being
/// typed. Text exceeding the command limits or containing control characters returns no terms.
pub fn search_terms(text: &str) -> Vec<Term> {
    parse(text).unwrap_or_default()
}

pub(super) fn parse(text: &str) -> Result<Vec<Term>, Error> {
    if text.len() > MAX_BYTES || text.chars().any(char::is_control) {
        return Err(Error::Read);
    }

    let mut terms = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    let mut quote_started = false;
    let mut colon = None;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                quoted = !quoted;
                quote_started = true;
            }
            '\\' => {
                token.push(
                    chars
                        .next_if(|next| matches!(*next, '\\' | '"'))
                        .unwrap_or(ch),
                );
            }
            ':' if !quote_started && colon.is_none() => {
                colon = Some(token.len());
                token.push(ch);
            }
            ch if ch.is_whitespace() && !quoted => {
                push_term(&mut terms, std::mem::take(&mut token), colon.take())?;
                quote_started = false;
            }
            ch => token.push(ch),
        }
    }
    push_term(&mut terms, token, colon)?;
    Ok(terms)
}

fn push_term(terms: &mut Vec<Term>, token: String, colon: Option<usize>) -> Result<(), Error> {
    if let Some(term) = term(token, colon) {
        if terms.len() == MAX_TERMS {
            return Err(Error::Read);
        }
        terms.push(term);
    }
    Ok(())
}

fn term(token: String, colon: Option<usize>) -> Option<Term> {
    if token.is_empty() {
        return None;
    }
    let Some(colon) = colon else {
        return Some(Term::Any(token));
    };
    let field = token[..colon].to_ascii_lowercase();
    let value = &token[colon + 1..];
    match field.as_str() {
        "from" => (!value.is_empty()).then(|| Term::From(value.to_owned())),
        "to" => (!value.is_empty()).then(|| Term::To(value.to_owned())),
        "subject" => (!value.is_empty()).then(|| Term::Subject(value.to_owned())),
        "body" => (!value.is_empty()).then(|| Term::Body(value.to_owned())),
        "is" => match value.to_ascii_lowercase().as_str() {
            "" => None,
            "unread" => Some(Term::Unread(true)),
            "read" => Some(Term::Unread(false)),
            "starred" => Some(Term::Starred(true)),
            "unstarred" => Some(Term::Starred(false)),
            _ => Some(Term::Any(token)),
        },
        _ => Some(Term::Any(token)),
    }
}

impl Term {
    pub(super) fn text(&self) -> Option<&str> {
        match self {
            Self::Any(text)
            | Self::From(text)
            | Self::To(text)
            | Self::Subject(text)
            | Self::Body(text) => Some(text),
            Self::Unread(_) | Self::Starred(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fields_phrases_and_message_filters() {
        assert_eq!(
            search_terms(
                r#"memo quarterly FROM:alice to:me Subject:"budget review" body:"Café au lait" IS:Unread is:Starred"#
            ),
            [
                Term::Any("memo".into()),
                Term::Any("quarterly".into()),
                Term::From("alice".into()),
                Term::To("me".into()),
                Term::Subject("budget review".into()),
                Term::Body("Café au lait".into()),
                Term::Unread(true),
                Term::Starred(true),
            ],
        );
        assert_eq!(
            search_terms("is:read is:unstarred"),
            [Term::Unread(false), Term::Starred(false)],
        );
    }

    #[test]
    fn supports_quotes_in_progress_and_literal_syntax() {
        assert_eq!(
            search_terms(r#""from:alice" subject:"hello \"there\"\\again"#),
            [
                Term::Any("from:alice".into()),
                Term::Subject(r#"hello "there"\again"#.into())
            ],
        );
        assert_eq!(search_terms("from:"), []);
        assert_eq!(search_terms("ticket:42"), [Term::Any("ticket:42".into())]);
    }

    #[test]
    fn rejects_control_characters_and_oversized_queries() {
        assert_eq!(parse("Alice\r\nUID FETCH"), Err(Error::Read));
        assert_eq!(parse(&"a ".repeat(MAX_TERMS + 1)), Err(Error::Read));
        assert_eq!(parse(&"a".repeat(MAX_BYTES + 1)), Err(Error::Read));
    }
}
