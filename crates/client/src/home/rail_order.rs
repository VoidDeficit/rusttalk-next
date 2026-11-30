//! The order of servers in the rail, picked by dragging or from a server's menu (#737).
//!
//! `Home::servers` keeps its order, since views and dialogs point into it by index; the
//! rail shows it sorted by `Settings::server_order`, which syncs between devices.

use eframe::egui::{self, CursorIcon, Id as UiId, Rect, Response, Sense, Stroke, Ui};
use url::Url;

use super::Home;

/// More addresses than anyone joins servers; a synced value from elsewhere is cut here.
const MAX_SAVED: usize = 500;

/// Indices into `servers`: the saved ones in their saved order, then the rest as joined.
pub(super) fn arrange(servers: &[&Url], saved: &[String]) -> Vec<usize> {
    let saved = &saved[..saved.len().min(MAX_SAVED)];
    let mut order: Vec<usize> = (0..servers.len()).collect();
    order.sort_by_key(|index| {
        let address = servers[*index].as_str();
        (saved.iter().position(|saved| saved == address)).unwrap_or(usize::MAX)
    });
    order
}

/// The order to save once this device shows its servers as `shown`. Servers this device
/// doesn't know (joined on another one) keep their saved places; the slots of the known
/// ones take `shown` in turn, and known servers not saved yet go last.
pub(super) fn merged(saved: &[String], shown: &[String]) -> Vec<String> {
    let mut next = shown.iter();
    let mut order: Vec<String> = (saved.iter().take(MAX_SAVED))
        .filter_map(|address| match shown.contains(address) {
            true => next.next().cloned(),
            false => Some(address.clone()),
        })
        .collect();
    order.extend(next.cloned());
    order
}

/// `order` with the server at `from` put in `slot`, counted without it.
pub(super) fn moved(order: &[usize], from: usize, slot: usize) -> Vec<usize> {
    let mut order: Vec<usize> = order.iter().copied().filter(|i| *i != from).collect();
    order.insert(slot.min(order.len()), from);
    order
}

impl Home {
    pub(super) fn rail_order(&self) -> Vec<usize> {
        let addresses: Vec<&Url> = self.servers.iter().map(|s| &s.address).collect();
        arrange(&addresses, &self.voice.audio.snapshot().server_order)
    }

    /// Show the servers in this order here and on the other devices.
    pub(super) fn set_rail_order(&mut self, order: &[usize]) {
        let shown: Vec<String> = (order.iter())
            .map(|index| self.servers[*index].address.to_string())
            .collect();
        let mut settings = self.voice.audio.settings();
        let saved = merged(&settings.server_order, &shown);
        if settings.server_order == saved {
            return;
        }
        settings.server_order = saved;
        self.voice.audio.set_settings(settings);
        self.publish_settings();
    }

    /// Move the server one place up or down in the rail.
    pub(super) fn step_server(&mut self, index: usize, up: bool) {
        let order = self.rail_order();
        let Some(at) = order.iter().position(|i| *i == index) else {
            return;
        };
        let slot = if up { at.checked_sub(1) } else { Some(at + 1) };
        if let Some(slot) = slot.filter(|slot| *slot < order.len()) {
            self.set_rail_order(&moved(&order, index, slot));
        }
    }

    /// Whether the server can move up and down from where it is.
    pub(super) fn can_step(&self, index: usize) -> (bool, bool) {
        let order = self.rail_order();
        let at = order.iter().position(|i| *i == index);
        (
            at.is_some_and(|at| at > 0),
            at.is_some_and(|at| at + 1 < order.len()),
        )
    }
}

fn drag_id() -> UiId {
    UiId::unique("server rail drag")
}

/// Let the rail button be dragged; touch screens scroll the rail instead and use the menu.
pub(super) fn draggable(button: Response) -> Response {
    if crate::ui::TOUCH {
        button
    } else {
        button.interact(Sense::click_and_drag())
    }
}

/// After the rail's server buttons, in the shown order: follow a drag and, on release,
/// save where it landed.
pub(super) fn drag(ui: &Ui, home: &mut Home, buttons: &[(usize, Response)]) {
    if let Some((index, _)) = buttons.iter().find(|(_, b)| b.drag_started()) {
        let address = home.servers[*index].address.clone();
        ui.data_mut(|data| data.insert_temp(drag_id(), address));
    }
    let Some(address) = ui.data(|data| data.get_temp::<Url>(drag_id())) else {
        return;
    };
    let found = (buttons.iter())
        .find(|(index, _)| (home.servers.get(*index)).is_some_and(|s| s.address == address));
    let Some((dragged, button)) = found else {
        ui.data_mut(|data| data.remove::<Url>(drag_id()));
        return;
    };
    let others: Vec<Rect> = (buttons.iter())
        .filter(|(index, _)| index != dragged)
        .map(|(_, b)| b.rect)
        .collect();
    let pointer = ui.ctx().pointer_interact_pos();
    // Let go outside the rail, as over the chat, nothing moves.
    let inside = pointer.is_some_and(|at| ui.clip_rect().contains(at));
    let slot = pointer.map_or(0, |at| {
        others.iter().filter(|r| r.center().y < at.y).count()
    });
    if button.drag_stopped() {
        ui.data_mut(|data| data.remove::<Url>(drag_id()));
        if inside {
            let order: Vec<usize> = buttons.iter().map(|(index, _)| *index).collect();
            home.set_rail_order(&moved(&order, *dragged, slot));
        }
        return;
    }
    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    let accent = crate::ui::accent(ui).base;
    let y = match slot {
        0 => others.first().map(|r| r.top() - 2.0),
        n => others.get(n - 1).map(|r| r.bottom() + 2.0),
    };
    if let Some(y) = y.filter(|_| inside) {
        ui.painter()
            .hline(button.rect.x_range(), y, Stroke::new(3.0, accent));
    }
    // A copy of the button under the pointer, with the server's initials.
    if let Some(at) = pointer {
        let size = button.rect.size();
        let name = super::initials(home.servers[*dragged].name());
        egui::Area::new(drag_id().with("ghost"))
            .order(egui::Order::Tooltip)
            .fixed_pos(at - size / 2.0)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let painter = ui.painter();
                painter.rect_filled(rect, size.x / 3.0, accent);
                let font = egui::FontId::proportional(crate::ui::TEXT_BODY);
                let white = egui::Color32::WHITE;
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    name,
                    font,
                    white,
                );
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(name: &str) -> Url {
        Url::parse(&format!("https://{name}.example")).unwrap()
    }

    #[test]
    fn saved_servers_come_first_in_their_order_then_the_rest() {
        let (a, b, c, d) = (url("a"), url("b"), url("c"), url("d"));
        let servers = [&a, &b, &c, &d];
        assert_eq!(arrange(&servers, &[]), [0, 1, 2, 3]);
        let saved = [c.to_string(), "https://gone.example/".into(), a.to_string()];
        assert_eq!(arrange(&servers, &saved), [2, 0, 1, 3]);
    }

    #[test]
    fn a_moved_server_lands_in_its_slot() {
        assert_eq!(moved(&[0, 1, 2, 3], 3, 0), [3, 0, 1, 2]);
        assert_eq!(moved(&[0, 1, 2, 3], 0, 2), [1, 2, 0, 3]);
        assert_eq!(moved(&[0, 1, 2, 3], 1, 9), [0, 2, 3, 1]);
    }

    /// One device knows A, X and B; another only A and B and moves B first. X keeps
    /// its saved place instead of dropping out of the order.
    #[test]
    fn a_device_keeps_the_places_of_servers_it_doesnt_know() {
        let (a, x, b) = (url("a"), url("x"), url("b"));
        let saved = [a.to_string(), x.to_string(), b.to_string()];
        // The second device.
        let servers = [&a, &b];
        let order = arrange(&servers, &saved);
        assert_eq!(order, [0, 1]);
        let shown: Vec<String> = (moved(&order, 1, 0).iter())
            .map(|index| servers[*index].to_string())
            .collect();
        let saved = merged(&saved, &shown);
        assert_eq!(saved, [b.to_string(), x.to_string(), a.to_string()]);
        // The first device shows it with X still in its slot.
        assert_eq!(arrange(&[&a, &x, &b], &saved), [2, 1, 0]);
        // A server not saved yet goes last.
        let c = url("c");
        let shown = [c.to_string(), a.to_string(), b.to_string()];
        assert_eq!(
            merged(&saved, &shown),
            [c.to_string(), x.to_string(), a.to_string(), b.to_string()]
        );
    }
}
