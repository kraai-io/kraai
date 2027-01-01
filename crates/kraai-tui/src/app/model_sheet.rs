use super::types::{RuntimeRequest, UiMode};
use super::ui::{next_wrapping, previous_wrapping};
use super::{App, AppState};
use std::time::Instant;

mod images;
mod motion;
mod view;
use kraai_runtime::Model;
pub(super) use motion::Motion;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
pub(super) use view::{NAME_COLUMN, PickerView, Row, TAG, in_picker, reach};

impl AppState {
    pub(super) fn find_model(&self, provider_id: &str, model_id: &str) -> Option<&Model> {
        self.models
            .by_provider
            .get(provider_id)?
            .iter()
            .find(|model| model.id == model_id)
    }

    pub(super) fn is_current_model(&self, provider_id: &str, model_id: &str) -> bool {
        self.models.selected_provider_id.as_deref() == Some(provider_id)
            && self.models.selected_model_id.as_deref() == Some(model_id)
    }

    pub(super) fn highlighted_model(&self) -> Option<(&str, &Model)> {
        let models = self.filtered_models();
        let index = self.sheet.index.min(models.len().checked_sub(1)?);
        models.get(index).copied()
    }

    pub(super) fn advance_model_picker(&mut self, now: Instant) -> bool {
        let view = (self.mode == UiMode::Model)
            .then(|| self.picker_view())
            .flatten();
        let Some(view) = view else {
            self.sheet.motion = Motion::default();
            return false;
        };
        let smooth = self.picker_images(&view).is_some();
        self.sheet.motion.advance(&view, smooth, now)
    }

    fn model_position(&self, provider_id: &str, model_id: &str) -> Option<usize> {
        self.filtered_models()
            .iter()
            .position(|(provider, model)| *provider == provider_id && model.id == model_id)
    }
}

impl App {
    pub(super) fn open_model_sheet(&mut self, query: String) {
        self.open_sheet(UiMode::Model);
        self.state.sheet.query.set(query);
        if self.state.sheet.query.is_empty()
            && let Some((provider_id, model_id)) = self
                .state
                .models
                .selected_provider_id
                .as_deref()
                .zip(self.state.models.selected_model_id.as_deref())
        {
            self.state.sheet.index = self
                .state
                .model_position(provider_id, model_id)
                .unwrap_or(0);
        }
        self.settle_highlighted_model();
        self.request(RuntimeRequest::ListModels);
        self.request(RuntimeRequest::RefreshModelLists);
    }

    pub(super) fn return_to_model_sheet(&mut self, provider_id: &str, model_id: &str) {
        self.open_sheet(UiMode::Model);
        self.state.sheet.index = self
            .state
            .model_position(provider_id, model_id)
            .unwrap_or(0);
        self.settle_highlighted_model();
    }

    pub(super) fn handle_model_key_event(&mut self, key: KeyEvent) {
        self.step_model_sheet(key);
        self.settle_highlighted_model();
    }

    fn step_model_sheet(&mut self, key: KeyEvent) {
        self.state.sheet.notice = None;
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "every other key edits the filter or uses the model"
        )]
        match key.code {
            KeyCode::Left | KeyCode::Right if key.modifiers.is_empty() => {
                self.step_picker_column(key.code == KeyCode::Right);
                return;
            }
            KeyCode::Up | KeyCode::BackTab => return self.turn_picker(false),
            KeyCode::Down | KeyCode::Tab => return self.turn_picker(true),
            _ => {}
        }
        if self.filter_sheet(key, "/model") {
            return;
        }
        let Some((provider_id, model_id, name)) = self
            .state
            .highlighted_model()
            .map(|(provider, model)| (provider.to_owned(), model.id.clone(), model.name.clone()))
        else {
            return;
        };
        if key.code == KeyCode::Enter {
            self.select_model(&provider_id, &model_id);
        } else if key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL {
            if self.state.model_has_more_settings(&provider_id, &model_id) {
                self.open_model_settings(provider_id, model_id);
            } else {
                self.state.sheet.notice = Some(format!("{name} has no other settings"));
            }
        }
    }

    fn step_picker_column(&mut self, right: bool) {
        let Some(view) = self.state.picker_view() else {
            return;
        };
        self.state.sheet.motion.follow(&view);
        self.state.sheet.motion.start();
        let next = if right {
            (view.column + 1..=view.sides.len()).find(|column| view.selectable(*column))
        } else {
            (0..view.column)
                .rev()
                .find(|column| view.selectable(*column))
        };
        self.state.sheet.column = next.unwrap_or(view.column);
    }

    fn turn_picker(&mut self, down: bool) {
        let Some(view) = self.state.picker_view() else {
            return;
        };
        self.state.sheet.motion.follow(&view);
        self.state.sheet.motion.start();
        let step = |index: usize, count: usize| {
            if down {
                next_wrapping(index, count)
            } else {
                previous_wrapping(index, count)
            }
        };
        let direction = if down { 1 } else { -1 };
        let Some(side) = view
            .column
            .checked_sub(1)
            .and_then(|side| view.sides.get(side))
        else {
            let count = self.state.filtered_models().len();
            let index = self.state.sheet.index.min(count.saturating_sub(1));
            self.state.sheet.index = step(index, count);
            self.settle_highlighted_model();
            if let Some(next) = self.state.picker_view() {
                let rows = view.rows.len().max(1) as isize;
                let moved = (next.row as isize - view.row as isize) * direction;
                let motion = &mut self.state.sheet.motion;
                motion.turn(0, moved.rem_euclid(rows) * direction);
                motion.settle_sides(&next);
            }
            return;
        };
        let count = side.items.len();
        let Some((provider_id, model_id)) = self
            .state
            .highlighted_model()
            .map(|(provider, model)| (provider.to_owned(), model.id.clone()))
        else {
            return;
        };
        if let Some(option) = &side.option
            && count > 1
            && let Some(item) = side.items.get(step(side.chosen, count))
        {
            match self.set_model_option(&provider_id, &model_id, option, &item.id) {
                Ok(()) => self.state.sheet.motion.turn(view.column, direction),
                Err(error) => self.state.sheet.notice = Some(error),
            }
        }
    }

    pub(super) fn select_model(&mut self, provider_id: &str, model_id: &str) {
        if self.state.find_model(provider_id, model_id).is_none() {
            return;
        }
        let values = self.state.model_option_values(provider_id, model_id);
        self.remember_model_options();
        self.state.models.selected_provider_id = Some(provider_id.to_owned());
        self.state.models.selected_model_id = Some(model_id.to_owned());
        self.state.models.selected_options = values;
        self.save_model_selection();
        self.close_sheet();
    }
}
