//! The on-screen keyboard types into a hidden `UITextView` (docs/mobile.md, iPhone).
//!
//! winit 0.30's view takes plain keys only (`UIKeyInput`): no suggestions,
//! autocorrect or spell check, and kana, pinyin and hangul keyboards typed nothing,
//! as they need marked text (`UITextInput`). So while an egui field has focus, a
//! hidden text view is the first responder instead, and UIKit's own text engine
//! does all of that. It holds the field's text around the cursor (nothing for
//! secrets), and `keyboard::Bridge` turns its changes into the same changes in the
//! field, as on Android. Everything runs on the main thread.

use std::{
    cell::{Cell, OnceCell, RefCell},
    ptr::NonNull,
};

use eframe::egui::{Context, Event, IMEPurpose, Id, Key, Modifiers, Rect};
use objc2::{
    AnyThread as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, Imp, NSObject, NSObjectProtocol, Sel},
    sel,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSRange, NSString};
use objc2_ui_kit::{
    UIColor, UIEdgeInsets, UIResponder, UIScrollView, UITextAutocapitalizationType,
    UITextAutocorrectionType, UITextInput as _, UITextInputTraits as _, UITextSmartDashesType,
    UITextSmartInsertDeleteType, UITextSmartQuotesType, UITextSpellCheckingType, UITextView,
    UIView,
};
use zeroize::Zeroizing;

use crate::keyboard::{
    Bridge, Buffer, Focus, Kind, Step, cursor, forget_shared, has_shared, is_return, set_cursor,
    start, wipe_text,
};

/// Frames a newly focused field gets to share its text before the buffer starts
/// empty.
const SHARE_WAIT: u8 = 3;

thread_local! {
    /// The hidden text view, once the window is there, and its delegate (which the
    /// view holds weakly).
    static VIEW: OnceCell<(Retained<TextView>, Retained<Delegate>)> = const { OnceCell::new() };
    static STATE: RefCell<State> = RefCell::default();
    /// Return presses not yet sent to egui as Enter.
    static RETURNS: Cell<u32> = const { Cell::new(0) };
    /// For the view's changes to paint a frame.
    static CTX: OnceCell<Context> = const { OnceCell::new() };
}

#[derive(Default)]
struct State {
    bridge: Bridge,
    focus: Focus,
    /// Start the view's text over (with the field's text) once the field has a
    /// cursor; `on_focus` for the first start after focus moved.
    start: bool,
    on_focus: bool,
    waited: u8,
}

define_class!(
    // SAFETY: UITextView may be subclassed; this has no ivars and no Drop.
    #[unsafe(super(UITextView, UIScrollView, UIView, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustTalkTextView"]
    struct TextView;

    // UIKit places the candidate window (and the keyboard's other popups) at the
    // caret: that is egui's cursor, where `frame_end` put this view.
    impl TextView {
        #[unsafe(method(caretRectForPosition:))]
        fn caret_rect(&self, _position: &AnyObject) -> CGRect {
            self.caret()
        }

        #[unsafe(method(firstRectForRange:))]
        fn first_rect(&self, _range: &AnyObject) -> CGRect {
            self.caret()
        }

        /// Nothing can be seen or selected here, so nothing is copied out of it (a
        /// hardware keyboard's Cmd+C would copy typed recovery words).
        #[unsafe(method(canPerformAction:withSender:))]
        fn can_perform(&self, action: Sel, sender: Option<&AnyObject>) -> Bool {
            if action == sel!(copy:) || action == sel!(cut:) {
                return Bool::NO;
            }
            // SAFETY: UITextView's own method, with the same arguments.
            unsafe { msg_send![super(self), canPerformAction: action, withSender: sender] }
        }
    }
);

impl TextView {
    fn caret(&self) -> CGRect {
        let bounds = self.bounds();
        CGRect::new(bounds.origin, CGSize::new(1.0, bounds.size.height))
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustTalkTextViewDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    // UIKit calls these on the main thread.
    impl Delegate {
        /// Return is Enter for egui (send, or a new line), not text.
        #[unsafe(method(textView:shouldChangeTextInRange:replacementText:))]
        fn should_change(&self, _view: &UITextView, _range: NSRange, text: &NSString) -> Bool {
            if is_return(&units(text)) {
                RETURNS.set(RETURNS.get() + 1);
                repaint();
                return Bool::NO;
            }
            Bool::YES
        }

        #[unsafe(method(textViewDidChange:))]
        fn did_change(&self, _view: &UITextView) {
            repaint();
        }

        #[unsafe(method(textViewDidChangeSelection:))]
        fn did_change_selection(&self, _view: &UITextView) {
            repaint();
        }
    }
);

fn repaint() {
    CTX.with(|ctx| {
        if let Some(ctx) = ctx.get() {
            ctx.request_repaint();
        }
    });
}

/// The hidden text view, made once the key window is there.
fn view() -> Option<Retained<TextView>> {
    VIEW.with(|cell| {
        if let Some((view, _)) = cell.get() {
            return Some(view.clone());
        }
        let mtm = MainThreadMarker::new()?;
        let window = super::key_window()?;
        let this = TextView::alloc(mtm).set_ivars(());
        let frame = CGRect::new(CGPoint::ZERO, CGSize::new(1.0, 1.0));
        // SAFETY: UITextView's initializer.
        let view: Retained<TextView> = unsafe { msg_send![super(this), initWithFrame: frame] };
        let clear = UIColor::clearColor();
        view.setBackgroundColor(Some(&clear));
        view.setTextColor(Some(&clear));
        // SAFETY: a plain colour, on the main thread.
        unsafe { view.setTintColor(Some(&clear)) };
        view.setTextContainerInset(UIEdgeInsets {
            top: 0.0,
            left: 0.0,
            bottom: 0.0,
            right: 0.0,
        });
        let this = Delegate::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's init.
        let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
        // SAFETY: UIKit's properties, with the types they take; the delegate stays
        // in `VIEW` for as long as the view.
        unsafe {
            let _: () = msg_send![&*view, setDelegate: &*delegate];
            // VoiceOver reads egui's fields, never this view.
            let _: () = msg_send![&*view, setIsAccessibilityElement: false];
            let _: () = msg_send![&*view, setAccessibilityElementsHidden: true];
        }
        set_traits(&view, Kind::Normal);
        window.addSubview(&view);
        forward_first_responder();
        let _ = cell.set((view.clone(), delegate));
        Some(view)
    })
}

/// winit's view becomes the first responder for `set_ime_allowed(true)` (and
/// `show_keyboard`), and resigns for `false`: once, give it methods that pass that
/// on to the text view, so the keyboard types there.
fn forward_first_responder() {
    let Some(class) = AnyClass::get(c"WinitUIView") else {
        tracing::warn!("no WinitUIView: the keyboard types into winit's view");
        return;
    };
    let become_: Responder = become_first_responder;
    let resign: Responder = resign_first_responder;
    for (selector, method) in [
        (sel!(becomeFirstResponder), become_),
        (sel!(resignFirstResponder), resign),
    ] {
        // SAFETY: `- (BOOL)method` with that signature, added to winit's own class
        // (which inherits both from UIResponder and doesn't override them).
        let added = unsafe {
            let imp = std::mem::transmute::<Responder, Imp>(method);
            objc2::ffi::class_addMethod(
                (class as *const AnyClass).cast_mut(),
                selector,
                imp,
                c"B@:".as_ptr(),
            )
        };
        if !added.as_bool() {
            tracing::warn!(?selector, "forwarding the keyboard failed");
        }
    }
}

type Responder = extern "C-unwind" fn(&AnyObject, Sel) -> Bool;

extern "C-unwind" fn become_first_responder(this: &AnyObject, _: Sel) -> Bool {
    if let Some((view, _)) = VIEW.with(|cell| cell.get().cloned()) {
        return Bool::new(view.becomeFirstResponder());
    }
    // SAFETY: UIView's own method.
    unsafe { msg_send![super(this, objc2::class!(UIView)), becomeFirstResponder] }
}

extern "C-unwind" fn resign_first_responder(this: &AnyObject, _: Sel) -> Bool {
    if let Some((view, _)) = VIEW.with(|cell| cell.get().cloned())
        && view.isFirstResponder()
    {
        return Bool::new(view.resignFirstResponder());
    }
    // SAFETY: UIView's own method.
    unsafe { msg_send![super(this, objc2::class!(UIView)), resignFirstResponder] }
}

/// Bring the keyboard back for a tap on the focused field, if it was put away.
pub fn show_keyboard() {
    if let Some(view) = view()
        && !view.isFirstResponder()
    {
        let _ = view.becomeFirstResponder();
    }
}

/// An NSString's UTF-16 units, wiped when dropped.
fn units(text: &NSString) -> Zeroizing<Vec<u16>> {
    let len = text.length();
    let mut units = Zeroizing::new(vec![0u16; len]);
    if len > 0 {
        // SAFETY: room for `len` units, the whole string.
        unsafe {
            text.getCharacters_range(NonNull::from(&mut units[..]).cast(), NSRange::new(0, len))
        };
    }
    units
}

// `selectedRanges` replaces these from iOS 18 only; one range is all there is here.
#[expect(deprecated)]
fn read(view: &TextView) -> Buffer {
    let range = view.selectedRange();
    let selection = (range.location, range.location.saturating_add(range.length));
    Buffer::from_utf16(&units(&view.text()), selection)
}

/// Start the view's text over, ending any composing.
#[expect(deprecated)]
fn write(view: &TextView, buffer: &Buffer) {
    let (units, (a, b)) = buffer.to_utf16();
    view.unmarkText();
    // SAFETY: `units.len()` units from `units`.
    let text = unsafe {
        NSString::initWithCharacters_length(
            NSString::alloc(),
            NonNull::from(&units[..]).cast(),
            units.len(),
        )
    };
    view.setText(Some(&text));
    view.setSelectedRange(NSRange::new(a, b - a));
}

/// Suggestions, autocorrect and spell check for normal fields; none of them, and
/// no learning, for recovery words and passwords.
fn set_traits(view: &TextView, kind: Kind) {
    let normal = kind == Kind::Normal;
    let (autocorrect, spelling, capitals, quotes, dashes, spacing) = match normal {
        true => (
            UITextAutocorrectionType::Yes,
            UITextSpellCheckingType::Yes,
            UITextAutocapitalizationType::Sentences,
            UITextSmartQuotesType::Default,
            UITextSmartDashesType::Default,
            UITextSmartInsertDeleteType::Default,
        ),
        false => (
            UITextAutocorrectionType::No,
            UITextSpellCheckingType::No,
            UITextAutocapitalizationType::None,
            UITextSmartQuotesType::No,
            UITextSmartDashesType::No,
            UITextSmartInsertDeleteType::No,
        ),
    };
    view.setAutocorrectionType(autocorrect);
    view.setSpellCheckingType(spelling);
    view.setAutocapitalizationType(capitals);
    view.setSmartQuotesType(quotes);
    view.setSmartDashesType(dashes);
    view.setSmartInsertDeleteType(spacing);
    view.setSecureTextEntry(kind == Kind::Password);
    if view.isFirstResponder() {
        // The keyboard is up: it reads the new traits now.
        view.reloadInputViews();
    }
}

/// From `ios::input`, before egui sees the frame's input: what the keyboard typed
/// since the last frame, then its Return presses.
pub fn input(ctx: &Context, events: &mut Vec<Event>) {
    CTX.with(|cell| {
        cell.get_or_init(|| ctx.clone());
    });
    if let Some(view) = view() {
        STATE.with_borrow_mut(|state| sync(ctx, &view, state, events));
    }
    for _ in 0..RETURNS.replace(0) {
        for pressed in [true, false] {
            events.push(Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        }
    }
}

fn sync(ctx: &Context, view: &TextView, state: &mut State, events: &mut Vec<Event>) {
    // Focus moves are handled at the frame end (`frame_end`).
    let focused = ctx.memory(|memory| memory.focused());
    let Some(field) = focused
        .filter(|_| ctx.egui_wants_keyboard_input())
        .filter(|_| focused == state.focus.focused)
    else {
        return;
    };
    let Some(cursor) = cursor(ctx, field) else {
        return;
    };
    if state.start {
        // A field shares itself from its first frame with focus.
        if !has_shared(ctx, field) && state.waited < SHARE_WAIT {
            state.waited += 1;
            ctx.request_repaint();
            return;
        }
        let at = start(ctx, &mut state.bridge, field, cursor, state.on_focus);
        if at != cursor {
            set_cursor(ctx, field, at);
        }
        state.start = false;
        state.on_focus = false;
        write(view, state.bridge.buffer());
        return;
    }
    let change = state.bridge.update(cursor, &read(view), events);
    if let Some(range) = change.cursor {
        set_cursor(ctx, field, range);
    }
    if change.restart {
        // The cursor moved in the field (a tap, or sending emptied it).
        state.bridge = Bridge::default();
        state.start = true;
        ctx.request_repaint();
    }
}

/// From `ios::frame`, at the end of the frame: wipe the typed text egui got, set
/// the keyboard up for the focused field, and put the view at its cursor.
pub fn frame_end(ctx: &Context, offset: eframe::egui::Vec2) {
    ctx.input_mut(|input| {
        wipe_text(&mut input.events);
        wipe_text(&mut input.raw.events);
    });
    let Some(view) = view() else { return };
    let ime = ctx.output(|output| output.ime);
    let focused = ctx.memory(|memory| memory.focused());
    let private = focused.is_some_and(|field| crate::ui::is_private(ctx, field));
    let kind = ime.map(|ime| match ime.purpose {
        IMEPurpose::Password => Kind::Password,
        _ if private => Kind::Private,
        _ => Kind::Normal,
    });
    STATE.with_borrow_mut(|state| {
        let (steps, moved) = state.focus.frame_end(focused, kind);
        if moved {
            // Forget the last field's text at once (also a secret's), keeping what
            // the new field shared, and start over for it.
            forget(ctx, &view, state, focused);
        }
        for step in steps {
            match step {
                Step::Settings(kind) => set_traits(&view, kind),
                // `forget` emptied the view; iOS has no action key count.
                Step::Wipe | Step::CountActions => {}
            }
        }
    });
    if let Some(ime) = ime {
        place(&view, ime.cursor_rect, offset, ctx.zoom_factor());
    }
}

fn forget(ctx: &Context, view: &TextView, state: &mut State, focused: Option<Id>) {
    state.bridge = Bridge::default();
    forget_shared(ctx, focused);
    state.start = true;
    state.on_focus = true;
    state.waited = 0;
    write(view, &Buffer::default());
}

/// Put the view on egui's cursor (`offset`: where egui's screen starts, in egui
/// points), in the window's points.
fn place(view: &TextView, cursor: Rect, offset: eframe::egui::Vec2, zoom: f32) {
    let top = (cursor.min + offset) * zoom;
    let frame = CGRect::new(
        CGPoint::new(f64::from(top.x), f64::from(top.y)),
        CGSize::new(1.0, f64::from((cursor.height() * zoom).max(1.0))),
    );
    if view.frame() != frame {
        view.setFrame(frame);
    }
}
