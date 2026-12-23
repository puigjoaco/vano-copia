//! El micrófono solo existe en PipeWire durante una solicitud del receptor.
use crate::service::notice;
use anyhow::{Context, Result, ensure};
use pipewire::{
    self as pw,
    properties::properties,
    spa,
    stream::{StreamFlags, StreamRc, StreamState},
    types::ObjectType,
};
use spa::{
    buffer::{
        ChunkFlags,
        meta::{MetaHeader, MetaHeaderFlags},
    },
    param::ParamType,
    pod::Pod,
    utils::Id,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
use transport::voice::Capture;

fn append(pcm: &mut Vec<i16>, bytes: &[u8], chunk: ChunkFlags, header: MetaHeaderFlags) {
    // libspa 0.10 conserva EMPTY en los bits sin nombre de ChunkFlags.
    if !chunk.is_empty() || header.intersects(MetaHeaderFlags::GAP | MetaHeaderFlags::CORRUPTED) {
        pcm.resize(pcm.len() + bytes.len() / 2, 0);
    } else {
        pcm.extend(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| i16::from_le_bytes([p[0], p[1]])),
        );
    }
}

fn apply_mute(pcm: &mut [i16], previous: &mut bool, muted: bool) -> bool {
    if muted {
        pcm.fill(0);
    }
    std::mem::replace(previous, muted) != muted
}

fn muted(props: &Pod) -> Option<bool> {
    props
        .as_object()
        .ok()?
        .find_prop(Id(spa::sys::SPA_PROP_mute))?
        .value()
        .get_bool()
        .ok()
}

fn source_allowed(class: Option<&str>, name: Option<&str>) -> bool {
    matches!(class, Some("Audio/Source" | "Audio/Source/Virtual"))
        && !matches!(name, None | Some("Vano" | "VanoMic"))
}

// Seguir la fuente que WirePlumber enlazó al visor, incluso si cambia durante
// una llamada. El silencio de otra entrada no debe disparar un aviso.
fn watch_mute(registry: pw::registry::RegistryRc, stream: StreamRc) -> impl Fn() -> bool {
    let nodes = Rc::new(RefCell::new(HashMap::new()));
    let links = Rc::new(RefCell::new(HashMap::new()));
    let (added, linked, removed) = (nodes.clone(), links.clone(), links.clone());
    let bind = registry.clone();
    let listener = registry
        .add_listener_local()
        .global(move |obj| {
            let Some(props) = obj.props else { return };
            let id = |key| props.get(key).and_then(|s| s.parse::<u32>().ok());
            if obj.type_ == ObjectType::Node
                && source_allowed(props.get("media.class"), props.get("node.name"))
            {
                added.borrow_mut().insert(obj.id, obj.to_owned());
            } else if obj.type_ == ObjectType::Link
                && id("link.input.node") == Some(stream.node_id())
            {
                // Incluso un segundo enlace podría mezclar el monitor de
                // salida con la voz. Silenciar hasta reconocerlos todos.
                linked.borrow_mut().insert(obj.id, None);
                let nodes = added.borrow();
                let Some(source) = id("link.output.node") else {
                    return;
                };
                let Some(global) = nodes.get(&source) else {
                    return;
                };
                let Ok(node) = bind.bind::<pw::node::Node, _>(global) else {
                    return;
                };
                let flag = Rc::new(Cell::new(false));
                let update = flag.clone();
                let listener = node
                    .add_listener_local()
                    .param(move |_, _, _, _, props| {
                        if let Some(value) = props.and_then(muted) {
                            update.set(value);
                        }
                    })
                    .register();
                node.subscribe_params(&[ParamType::Props]);
                linked
                    .borrow_mut()
                    .insert(obj.id, Some((listener, node, flag)));
            }
        })
        .global_remove(move |id| {
            nodes.borrow_mut().remove(&id);
            removed.borrow_mut().remove(&id);
        })
        .register();
    move || {
        let _keep_alive = &listener;
        let links = links.borrow();
        links.is_empty()
            || links
                .values()
                .any(|link| link.as_ref().is_none_or(|(_, _, muted)| muted.get()))
    }
}

fn record(capture: &mut Capture, request: u16) -> Result<()> {
    capture.restart()?;
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None)?;
    let stream = StreamRc::new(
        core.clone(),
        "Vano",
        properties! {
            "media.type" => "Audio",
            "media.category" => "Capture",
            "media.name" => "Vano",
            "node.name" => "VanoMicrofonoVisor",
            "node.latency" => "480/48000",
        },
    )?;
    let muted = Rc::new(watch_mute(core.get_registry_rc()?, stream.clone()));
    let blocked = muted.clone();
    let samples = Rc::new(RefCell::new(Vec::new()));
    let input = samples.clone();
    let _listener = stream
        .add_local_listener::<()>()
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let header = buffer
                .find_meta::<MetaHeader>()
                .map_or(MetaHeaderFlags::empty(), |h| h.flags());
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let offset = data.chunk().offset() as usize;
            let size = data.chunk().size() as usize;
            let flags = data.chunk().flags();
            if let Some(bytes) = data.data().and_then(|b| b.get(offset..offset + size)) {
                // Un enlace de monitor puede desaparecer en la misma vuelta
                // del bucle, antes de enviar el lote. Descartar la mezcla aquí.
                let flags = if blocked() {
                    ChunkFlags::CORRUPTED
                } else {
                    flags
                };
                append(&mut input.borrow_mut(), bytes, flags, header);
            }
        })
        .register()?;
    let format = media::audio::pcm(1)?;
    stream.connect(
        spa::utils::Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut [Pod::from_bytes(&format).context("micrófono")?],
    )?;
    let mut warned = false;
    let mut last = Instant::now();
    while capture.requested() == request {
        let n = main
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(10)));
        ensure!(n >= 0 || n == -4, "PipeWire micrófono {n}");
        ensure!(
            !matches!(
                stream.state(),
                StreamState::Error(_) | StreamState::Unconnected
            ) && last.elapsed() < Duration::from_secs(2),
            "micrófono sin datos"
        );
        let silent = muted();
        let mut pcm = samples.borrow_mut();
        if !pcm.is_empty() && apply_mute(&mut pcm, &mut warned, silent) {
            capture.restart()?;
            if silent {
                tokio::spawn(notice(
                    "La entrada de audio del visor está silenciada.",
                    2200,
                ));
            }
        }
        if !pcm.is_empty() {
            last = Instant::now();
            capture.push(request, &pcm)?;
            pcm.clear();
        }
    }
    Ok(())
}

pub(super) fn capture(mut capture: Capture) -> Result<()> {
    pw::init();
    let mut failed = false;
    while !capture.closed() {
        let request = capture.requested();
        if request == 0 {
            thread::sleep(Duration::from_millis(10));
        } else if record(&mut capture, request).is_err() {
            if !failed {
                tokio::spawn(notice("El micrófono del visor no está disponible.", 2200));
                failed = true;
            }
            for _ in 0..50 {
                if capture.requested() != request {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        } else {
            failed = false;
        }
    }
    Ok(())
}

#[test]
fn microphone_excludes_local_monitors_and_remote_voice() {
    for (class, name) in [
        ("Audio/Sink", "Vano"),
        ("Audio/Sink", "Altavoz"),
        ("Audio/Source", "VanoMic"),
        ("Audio/Source/Virtual", "Vano"),
    ] {
        assert!(!source_allowed(Some(class), Some(name)));
    }
    assert!(source_allowed(Some("Audio/Source"), Some("USB")));
    assert!(source_allowed(Some("Audio/Source/Virtual"), Some("Filtro")));
}

#[test]
fn system_mute_is_an_explicit_boolean_on_the_source() -> Result<()> {
    use spa::{
        pod::{Object, Property, Value, serialize::PodSerializer},
        utils::SpaTypes,
    };
    use std::io::Cursor;
    assert_eq!(
        muted(Pod::from_bytes(&media::audio::pcm(1)?).unwrap()),
        None
    );
    for state in [false, true] {
        let props = Value::Object(Object {
            type_: SpaTypes::ObjectParamProps.as_raw(),
            id: ParamType::Props.as_raw(),
            properties: vec![Property::new(spa::sys::SPA_PROP_mute, Value::Bool(state))],
        });
        let data = PodSerializer::serialize(Cursor::new(Vec::new()), &props)
            .unwrap()
            .0
            .into_inner();
        assert_eq!(muted(Pod::from_bytes(&data).unwrap()), Some(state));
    }
    Ok(())
}

#[test]
fn gap_empty_and_corrupt_chunks_never_replay_old_samples() {
    let mut pcm = vec![];
    let chunk = ChunkFlags::empty();
    let header = MetaHeaderFlags::empty();
    let empty = ChunkFlags::from_bits_retain(2);
    for (flags, meta) in [
        (chunk, header),
        (empty, header),
        (ChunkFlags::CORRUPTED, header),
        (chunk, MetaHeaderFlags::GAP),
        (chunk, MetaHeaderFlags::CORRUPTED),
    ] {
        append(&mut pcm, &[1, 0, 255, 255], flags, meta);
    }
    assert_eq!(pcm, [1, -1, 0, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn silence_preserves_duration_and_only_warns_on_transition() {
    let mut previous = false;
    for (muted, changed) in [(true, true), (true, false), (false, true), (true, true)] {
        let mut pcm = [9, 1];
        assert_eq!(apply_mute(&mut pcm, &mut previous, muted), changed);
        assert_eq!(pcm, if muted { [0, 0] } else { [9, 1] });
    }
}
