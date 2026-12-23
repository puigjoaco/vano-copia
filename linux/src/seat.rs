//! Solo el compositor de la sesión local de SDDM actualmente activa.
use std::{
    ffi::{CStr, CString, c_char},
    os::fd::{AsRawFd, BorrowedFd},
};

#[link(name = "systemd")]
unsafe extern "C" {
    fn sd_seat_get_active(seat: *const c_char, session: *mut *mut c_char, uid: *mut u32) -> i32;
    fn sd_session_get_class(session: *const c_char, class: *mut *mut c_char) -> i32;
    fn sd_session_get_service(session: *const c_char, service: *mut *mut c_char) -> i32;
    fn sd_session_get_type(session: *const c_char, kind: *mut *mut c_char) -> i32;
    fn sd_peer_get_session(fd: i32, session: *mut *mut c_char) -> i32;
}

// sd-login devuelve una cadena terminada en NUL asignada con malloc.
fn value(call: impl FnOnce(*mut *mut c_char) -> i32) -> Option<CString> {
    let mut ptr = std::ptr::null_mut();
    if call(&mut ptr) < 0 || ptr.is_null() {
        return None;
    }
    // SAFETY: cada llamada de este módulo entrega al llamador la propiedad de ptr.
    unsafe {
        let owned = CStr::from_ptr(ptr).to_owned();
        libc::free(ptr.cast());
        Some(owned)
    }
}

#[derive(PartialEq, Eq)]
pub struct Greeter {
    uid: u32,
    session: CString,
}

impl Greeter {
    pub fn active(expected: u32) -> Option<Self> {
        let mut uid = 0;
        // SAFETY: parámetros de salida válidos y cadenas vivas en cada consulta.
        unsafe {
            let session = value(|p| sd_seat_get_active(c"seat0".as_ptr(), p, &mut uid))?;
            let id = session.as_ptr();
            (uid != 0
                && uid == expected
                && value(|p| sd_session_get_class(id, p))?.as_c_str() == c"greeter"
                && value(|p| sd_session_get_service(id, p))?.as_c_str() == c"sddm-greeter"
                && value(|p| sd_session_get_type(id, p))?.as_c_str() == c"wayland")
                .then_some(Self { uid, session })
        }
    }

    pub fn id(&self) -> Result<&str, std::str::Utf8Error> {
        self.session.to_str()
    }

    pub fn current(&self) -> bool {
        Self::active(self.uid).as_ref() == Some(self)
    }

    pub(crate) fn owns(&self, fd: BorrowedFd<'_>) -> bool {
        // SAFETY: se consulta el par del socket Wayland que ya está conectado.
        value(|p| unsafe { sd_peer_get_session(fd.as_raw_fd(), p) }).as_ref() == Some(&self.session)
            && self.current()
    }
}
