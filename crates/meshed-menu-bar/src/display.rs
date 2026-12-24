use crate::{
    menu::{StatusModel, StatusProjector, TrayAttention},
    status::{FeedState, FeedUpdate},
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
    generation: u64,
    revision: u64,
    model: StatusModel,
    projector: StatusProjector,
}
impl Default for DisplayStream {
    fn default() -> Self {
        let mut projector = StatusProjector::default();
        let model = projector.project(&FeedState::Unavailable { last: None });
        Self {
            generation: 0,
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
    pub fn accept(&mut self, update: &FeedUpdate) -> Option<PanelUpdate> {
        (update.generation == self.generation).then(|| self.publish(&update.state))
    }
    pub fn invalidate(&mut self) -> PanelUpdate {
        self.generation += 1;
        self.model.connected = false;
        self.model.aggregate = "Unavailable";
        self.model.attention_count = None;
        if self.model.tray_attention == TrayAttention::Current {
            self.model.tray_attention = TrayAttention::LastKnown;
        }
        for repository in &mut self.model.repositories {
            repository.stale = true;
            for destination in &mut repository.destinations {
                destination.stale = true;
            }
        }
        self.advance()
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn publish(&mut self, state: &FeedState) -> PanelUpdate {
        self.model = self.projector.project(state);
        self.advance()
    }
    fn advance(&mut self) -> PanelUpdate {
        self.revision = self
            .revision
            .checked_add(1)
            .expect("display revision exhausted");
        self.status()
    }
}
