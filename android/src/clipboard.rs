//! La Activity solo atiende solicitudes con foco. Nunca retenemos la vista
//! ni su cerrojo durante una llamada al proveedor de contenidos.
use super::app;
use jni::{
    JNIEnv,
    objects::{JByteArray, JObject, JValue},
    sys::jboolean,
};
use tokio::sync::oneshot;
use transport::clipboard::{Clip, Command, Device};

pub(super) struct Clipboard {
    device: Device,
    read: Option<oneshot::Sender<Option<Clip>>>,
}

impl Clipboard {
    pub(super) fn new(device: Device) -> Self {
        Self { device, read: None }
    }

    fn offer(&mut self, clip: Option<Clip>, base: i64) {
        let clip = clip.filter(Clip::valid);
        if base >= 0 {
            let _ = self.device.changes.send((base as u64, clip.clone()));
        }
        if let Some(reply) = self.read.take() {
            let _ = reply.send(clip);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_clipboard(
    mut env: JNIEnv,
    _: JObject,
    adapter: JObject,
) -> jboolean {
    let command = {
        let mut state = app();
        let Some(board) = &mut state.clipboard else {
            return 0;
        };
        let Ok(command) = board.device.commands.try_recv() else {
            return 0;
        };
        if let Command::Read(reply) = command {
            if reply.is_closed() {
                return 0;
            }
            board.read = Some(reply);
            return 1;
        }
        command
    };
    if let Command::Set(clip, reply, guard) = command {
        let png = matches!(clip, Clip::Png(_));
        let (Clip::Png(data) | Clip::Text(data)) = clip;
        let applied = env.byte_array_from_slice(&data).is_ok_and(|bytes| {
            !reply.is_closed()
                && matches!(guard.has_changed(), Ok(false))
                && env
                    .call_method(
                        &adapter,
                        "set",
                        "([BZ)Z",
                        &[JValue::Object(&bytes), JValue::Bool(png.into())],
                    )
                    .and_then(|r| r.z())
                    .unwrap_or(false)
        });
        let _ = reply.send(applied);
    }
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_revision(_: JNIEnv, _: JObject) -> i64 {
    app()
        .clipboard
        .as_ref()
        .map_or(-1, |board| board.device.revision() as i64)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vano_Core_offer(
    env: JNIEnv,
    _: JObject,
    data: JByteArray,
    image: jboolean,
    base: i64,
) {
    let clip = env.convert_byte_array(data).ok().map(|bytes| {
        if image != 0 {
            Clip::Png(bytes)
        } else {
            Clip::Text(bytes)
        }
    });
    if let Some(board) = &mut app().clipboard {
        board.offer(clip, base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (Clipboard, tokio::sync::watch::Receiver<(u64, Option<Clip>)>) {
        let (device, _, _) = transport::clipboard::channel();
        let current = device.changes.subscribe();
        (Clipboard::new(device), current)
    }

    #[test]
    fn a_paste_reads_our_own_selection_without_announcing_it() {
        let (mut board, watcher) = setup();
        let (reply, mut result) = oneshot::channel();
        board.read = Some(reply);
        let fresh = Clip::Text("Prueba Ŧ y 🍊".as_bytes().to_vec());
        board.offer(Some(fresh.clone()), -1);
        assert!(result.try_recv().unwrap() == Some(fresh));
        assert!(!watcher.has_changed().unwrap());
    }

    #[test]
    fn invalid_or_sensitive_changes_invalidate_the_previous_selection_and_cancel_paste() {
        let (mut board, mut watcher) = setup();
        for rejected in [
            None,
            Some(Clip::Text(vec![0xff])),
            Some(Clip::Text(vec![0; transport::clipboard::MAX_TEXT + 1])),
            Some(Clip::Png(b"not-png".to_vec())),
        ] {
            board.offer(Some(Clip::Text(vec![b'a'])), 0);
            assert!(watcher.borrow_and_update().1.is_some());
            let (reply, mut result) = oneshot::channel();
            board.read = Some(reply);
            board.offer(rejected, 1);
            assert!(watcher.has_changed().unwrap());
            assert!(watcher.borrow_and_update().1.is_none());
            assert!(result.try_recv().unwrap().is_none());
        }
    }
}
