use super::*;

impl App {
    pub(super) fn device_chord(
        &mut self,
        key: PhysicalKey,
        state: ElementState,
    ) -> Option<&'static str> {
        if !self.focused
            || self.occluded
            || !state.is_pressed()
            || self.modifiers
                != (ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT)
        {
            return None;
        }
        if key == KeyCode::KeyW {
            self.camera_muted = !self.camera_muted;
            self.camera.set(self.active() && !self.camera_muted);
            return Some(if self.camera_muted {
                "Cámara de Vano desactivada."
            } else if media::camera::blocked() {
                "Cámara bloqueada. Pulsa Fn+F11 para desbloquearla."
            } else {
                "Cámara de Vano activada."
            });
        }
        if key != KeyCode::KeyB {
            return None;
        }
        // Winit ya excluyó repeticiones. La liberación se filtra en changed()
        // porque la B del atajo nunca se añadió al conjunto de teclas.
        self.microphone_muted = !self.microphone_muted;
        self.microphone.set(self.active() && !self.microphone_muted);
        Some(if !self.microphone_muted {
            "Micrófono de Vano activado."
        } else {
            "Micrófono de Vano desactivado."
        })
    }
}

impl Viewer {
    pub fn camera(&self) -> tokio::sync::watch::Receiver<u16> {
        self.app.camera.subscribe()
    }

    pub fn microphone(&self) -> tokio::sync::watch::Receiver<u16> {
        self.app.microphone.subscribe()
    }

    pub fn take_device_notice(&mut self) -> Option<&'static str> {
        self.app.device_notice.take()
    }
}

#[test]
fn microphone_toggle_survives_reconnect_and_only_consumes_the_exact_chord() -> Result<()> {
    use ElementState::{Pressed, Released};
    let mut app = App::default();
    let enabled = app.microphone.subscribe();
    let b = PhysicalKey::Code(KeyCode::KeyB);
    app.modifiers = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
    assert_eq!(app.device_chord(b, Pressed), None);
    let view = Viewport::new((1920, 1080), (1920, 1080));
    app.focus(true);
    app.shown = Some(view);
    app.update_audio()?;
    assert_eq!(*enabled.borrow(), 2);
    assert_eq!(app.device_chord(b, Released), None);
    assert_eq!(app.device_chord(KeyCode::KeyX.into(), Pressed), None);
    app.modifiers.remove(ModifiersState::SHIFT);
    assert_eq!(app.device_chord(b, Pressed), None);
    app.modifiers.insert(ModifiersState::SHIFT);
    app.key(b, Pressed);
    assert_eq!(
        app.device_notice.take(),
        Some("Micrófono de Vano desactivado.")
    );
    app.key(b, Released);
    assert_eq!(app.events.len(), 1);
    assert_eq!(*enabled.borrow(), 0);
    assert_eq!(app.audio.load(Ordering::Acquire), 2);
    app.reset_input();
    app.shown = Some(view);
    app.update_audio()?;
    let reconnected = app.microphone.subscribe();
    assert_eq!(*reconnected.borrow(), 0);
    app.key(b, Pressed);
    assert_eq!(
        app.device_notice.take(),
        Some("Micrófono de Vano activado.")
    );
    assert!(enabled.has_changed().is_err());
    assert_eq!(*reconnected.borrow(), 2);
    app.occluded = true;
    app.update_audio()?;
    assert_eq!(*reconnected.borrow(), 0);
    app.occluded = false;
    app.update_audio()?;
    assert_eq!(*reconnected.borrow(), 3);
    app.focus(false);
    app.update_audio()?;
    assert_eq!(*reconnected.borrow(), 0);
    Ok(())
}

#[test]
fn camera_and_microphone_are_independent() -> Result<()> {
    use ElementState::{Pressed, Released};
    let mut app = App::default();
    let camera = app.camera.subscribe();
    let mic = app.microphone.subscribe();
    let w = KeyCode::KeyW.into();
    let view = Viewport::new((1920, 1080), (1920, 1080));
    app.focus(true);
    app.shown = Some(view);
    app.update_audio()?;
    app.modifiers = ModifiersState::CONTROL | ModifiersState::ALT;
    assert_eq!(app.device_chord(w, Pressed), None);
    assert_eq!(*camera.borrow(), 2);
    app.modifiers.insert(ModifiersState::SHIFT);
    app.key(w, Pressed);
    app.key(w, Released);
    assert_eq!(app.events.len(), 1);
    assert_eq!(*camera.borrow(), 0);
    assert_eq!(*mic.borrow(), 2);
    app.reset_input();
    assert!(camera.has_changed().is_err());
    let camera = app.camera.subscribe();
    app.shown = Some(view);
    app.update_audio()?;
    assert_eq!(*camera.borrow(), 0);
    app.key(w, Pressed);
    assert_eq!(*camera.borrow(), 2);
    app.occluded = true;
    app.update_audio()?;
    assert_eq!(*camera.borrow(), 0);
    app.occluded = false;
    app.update_audio()?;
    assert_eq!(*camera.borrow(), 3);
    app.focus(false);
    app.update_audio()?;
    assert_eq!(*camera.borrow(), 0);
    Ok(())
}
