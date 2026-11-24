//! Read-state presentation from typed core results and metadata, never source text or error strings.
use lorengine::{
    query_stores::{ask::Answer, SpokenSide, StoreStatus},
    Error,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Empty,
    NoMatches,
    NotBuilt,
    Unavailable,
    ReadError,
    Busy,
    PrivateUnavailable,
}
impl Notice {
    pub fn title(self) -> &'static str {
        match self {
            Self::Empty => "Store is empty",
            Self::NoMatches => "No matching passages",
            Self::NotBuilt => "Store not built",
            Self::Unavailable => "Store unavailable",
            Self::ReadError => "Store unavailable",
            Self::Busy => "Store busy",
            Self::PrivateUnavailable => "Private sources unavailable in this session",
        }
    }
    pub fn detail(self) -> &'static str {
        match self {
            Self::Empty => "No passages in the selected stores.",
            Self::NoMatches | Self::PrivateUnavailable => "",
            Self::NotBuilt => "lorengine stores update builds it.",
            Self::Unavailable => "Cannot read selected store.",
            Self::ReadError => "The read could not be completed.",
            Self::Busy => "Another operation holds the store.",
        }
    }
    pub fn retry(self) -> bool {
        matches!(
            self,
            Self::NotBuilt | Self::Unavailable | Self::ReadError | Self::Busy
        )
    }
    pub fn error(error: &Error) -> Self {
        match error.public_class() {
            "storage_error" | "internal_error" | "not_queryable" => Self::Unavailable,
            "mutation_busy" => Self::Busy,
            _ => Self::ReadError,
        }
    }
    pub fn answer(
        answer: &Answer,
        metadata: Option<&[StoreStatus]>,
        side: &SpokenSide,
    ) -> Option<Self> {
        let permitted: Vec<_> = answer
            .interpretation
            .stores
            .iter()
            .copied()
            .filter(|kind| side.allows_store(*kind))
            .collect();
        if !answer.interpretation.stores.is_empty() && permitted.is_empty() {
            return Some(Self::PrivateUnavailable);
        }
        if let Some(metadata) = metadata {
            let selected: Vec<_> = permitted
                .iter()
                .filter_map(|kind| metadata.iter().find(|s| s.store == *kind))
                .collect();
            if selected.iter().any(|s| !s.built) {
                return Some(Self::NotBuilt);
            }
            if answer.total == 0
                && !selected.is_empty()
                && selected.len() == permitted.len()
                && selected.iter().all(|s| s.built && s.passages == 0)
            {
                return Some(Self::Empty);
            }
        } else if answer.total == 0 {
            return Some(Self::Unavailable);
        }
        (answer.total == 0).then_some(Self::NoMatches)
    }
}
