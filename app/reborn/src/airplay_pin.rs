//! Pairing with an AirPlay 2 receiver that shows a code (an Apple TV, say).
//!
//! The receiver is asked to show the code on a worker thread (`PinSession::start`); once it
//! does, the keyboard opens for it. What is typed goes to a second worker (`finish`): the
//! pairing it leaves is kept, and the receiver is chosen again, now paired. A wrong code asks
//! the receiver for a new one and says so on the keyboard.
use crate::*;
use reborn_core::CastDevice;
use reborn_platform::raop::airplay2 as two;
use std::sync::mpsc::{channel, Receiver as Inbox, Sender};

/// The words for a code that did not fit.
const WRONG: &str = "Wrong code. Try again.";

/// What a worker found out.
enum Reply {
    /// The receiver was asked to show a code.
    Started {
        device: CastDevice,
        target: two::Target,
        note: String,
        result: Result<two::PinSession, two::Error>,
    },
    /// The code was tried.
    Paired {
        device: CastDevice,
        target: two::Target,
        result: Result<two::Pairing, two::Error>,
    },
}

/// A receiver that is showing a code.
struct Waiting {
    device: CastDevice,
    target: two::Target,
    session: two::PinSession,
}

/// The workers and what they are waiting for.
pub(crate) struct Pairer {
    replies: Sender<Reply>,
    inbox: Inbox<Reply>,
    waiting: Option<Waiting>,
}

impl Default for Pairer {
    fn default() -> Pairer {
        let (replies, inbox) = channel();
        Pairer {
            replies,
            inbox,
            waiting: None,
        }
    }
}

impl Runtime {
    /// Ask `device` to show a code; the keyboard opens when it does. `note` goes on the
    /// keyboard (why it is asked again).
    pub(crate) fn airplay_pin_start(
        &mut self,
        device: CastDevice,
        target: two::Target,
        note: &str,
    ) {
        self.airplay_pin.waiting = None;
        let replies = self.airplay_pin.replies.clone();
        let note = note.to_owned();
        let spawned = std::thread::Builder::new()
            .name("airplay-pin".into())
            .spawn(move || {
                let result = two::PinSession::start(&target);
                let _ = replies.send(Reply::Started {
                    device,
                    target,
                    note,
                    result,
                });
            });
        if spawned.is_err() {
            self.ui.flash("Can't pair right now");
        }
    }

    /// The code typed: try it on a worker.
    pub(crate) fn airplay_pin_typed(&mut self, pin: &str) {
        let Some(waiting) = self.airplay_pin.waiting.take() else {
            self.ui.flash("Select the device again");
            return;
        };
        let replies = self.airplay_pin.replies.clone();
        let pin = pin.to_owned();
        let Waiting {
            device,
            target,
            session,
        } = waiting;
        let spawned = std::thread::Builder::new()
            .name("airplay-pair".into())
            .spawn(move || {
                let result = session.finish(&pin);
                let _ = replies.send(Reply::Paired {
                    device,
                    target,
                    result,
                });
            });
        if spawned.is_err() {
            self.ui.flash("Can't pair right now");
        } else {
            self.ui.flash("Pairing...");
        }
    }

    /// Once per tick: take what the workers found out.
    pub(crate) fn airplay_pin_poll(&mut self) {
        // A keyboard that is gone gives up the code the receiver is showing.
        if self.airplay_pin.waiting.is_some()
            && !self.ui.keyboard.as_ref().is_some_and(|k| {
                matches!(k.purpose, reborn_ui::keyboard::Purpose::AirPlayPin { .. })
            })
        {
            self.airplay_pin.waiting = None;
        }
        while let Ok(reply) = self.airplay_pin.inbox.try_recv() {
            match reply {
                Reply::Started {
                    device,
                    target,
                    note,
                    result: Ok(session),
                } => {
                    self.ui.open_airplay_pin(device.name.clone(), &note);
                    self.airplay_pin.waiting = Some(Waiting {
                        device,
                        target,
                        session,
                    });
                    self.dirty.mark_both();
                }
                Reply::Started {
                    result: Err(error), ..
                } => {
                    self.ui.flash(error.text());
                    self.dirty.mark_both();
                }
                Reply::Paired {
                    device,
                    result: Ok(pairing),
                    ..
                } => {
                    if let Err(error) = self.airplay.keep_pairing(&device.id, pairing) {
                        self.log.emit(
                            Level::Warn,
                            "cast",
                            "airplay_pairing_not_saved",
                            &error.to_string(),
                            None,
                            json!({}),
                        );
                    }
                    self.ui.flash(format!("Paired with {}", device.name));
                    if let Err(error) =
                        self.effect(Effect::SetCastTarget(reborn_core::CastTarget::of(device)))
                    {
                        self.fail("cast", error);
                    }
                    self.dirty.mark_both();
                }
                Reply::Paired {
                    device,
                    target,
                    result: Err(two::Error::WrongPin),
                } => self.airplay_pin_start(device, target, WRONG),
                Reply::Paired {
                    result: Err(error), ..
                } => {
                    self.ui.flash(error.text());
                    self.dirty.mark_both();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wrong_code_words_are_the_ones_the_receiver_error_says() {
        assert_eq!(WRONG, two::Error::WrongPin.text());
    }
}
