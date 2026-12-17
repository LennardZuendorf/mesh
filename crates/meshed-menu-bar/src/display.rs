use crate::{
    menu::{StatusModel, StatusProjector},
    status::FeedState,
};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PanelUpdate {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub revision: String,
    pub model: StatusModel,
}

pub struct DisplayStream {
    revision: u64,
    model: StatusModel,
    projector: StatusProjector,
}
impl Default for DisplayStream {
    fn default() -> Self {
        let mut projector = StatusProjector::default();
        let model = projector.project(&FeedState::Unavailable { last: None });
        Self {
            revision: 0,
            model,
            projector,
        }
    }
}
impl DisplayStream {
    fn update(&self, kind: &'static str) -> PanelUpdate {
        PanelUpdate {
            kind,
            revision: self.revision.to_string(),
            model: self.model.clone(),
        }
    }
    pub fn status(&self) -> PanelUpdate {
        self.update("status")
    }
    pub fn opened(&self) -> PanelUpdate {
        self.update("opened")
    }
    pub fn publish(&mut self, state: &FeedState) -> PanelUpdate {
        self.revision = self
            .revision
            .checked_add(1)
            .expect("display revision exhausted");
        self.model = self.projector.project(state);
        self.status()
    }
}
