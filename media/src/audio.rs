//! El altavoz y el micrófono de sesión desaparecen con la conexión PipeWire.
use crate::playback::{Packets, Player};
use anyhow::{Context, Result, ensure};
use pipewire::{
    self as pw,
    metadata::Metadata,
    properties::properties,
    proxy::ProxyT,
    spa,
    stream::{StreamBox, StreamFlags, StreamState},
};
use spa::param::audio::{AudioFormat, AudioInfoRaw};
use spa::utils::result::AsyncSeq;
use std::{
    cell::{Cell, RefCell},
    io::Cursor,
    rc::Rc,
    time::{Duration, Instant},
};

const SINK: &str = "default.audio.sink";
const SOURCE: &str = "default.audio.source";
const INPUT: &str = "default.configured.audio.source";
const MIC: &str = r#"{"name":"VanoMic"}"#;
const CONFIGURED: &str = "default.configured.audio.sink";
const VANO: &str = r#"{"name":"Vano"}"#;

// Solo cambiamos la salida efectiva. WirePlumber vuelve a evaluar la selección
// guardada al desaparecer el nodo, incluso si el proceso muere sin despedirse.
#[derive(Default)]
struct Route {
    source: bool,
    started: bool,
    manual: bool,
    selected: bool,
    probe_until: Option<Instant>,
    pending: Option<(Instant, Instant)>,
    attempts: u32,
    events: u32,
}

impl Route {
    fn synced(&mut self, initial: AsyncSeq, id: u32, seq: AsyncSeq) {
        if id == 0 && seq == initial {
            self.started = true;
        }
    }

    fn probe(&mut self, now: Instant) -> bool {
        self.started
            && !self.manual
            && !self.selected
            && now < *self.probe_until.get_or_insert(now + Duration::from_secs(2))
    }

    fn update(&mut self, subject: u32, key: Option<&str>, value: Option<&str>) {
        if subject != 0 {
            return;
        }
        let (effective, configured, name) = if self.source {
            (SOURCE, INPUT, MIC)
        } else {
            (SINK, CONFIGURED, VANO)
        };
        match key {
            None if self.started => self.manual = true,
            Some(k) if k == configured && self.started => self.manual = true,
            Some(k) if k == effective => {
                self.events += 1;
                self.selected = value == Some(name);
                if self.selected
                    && let Some((first, _)) = self.pending.take()
                {
                    eprintln!(
                        "audio {k} confirmado_ms={} intentos={} eventos={}",
                        first.elapsed().as_millis(),
                        self.attempts,
                        self.events
                    );
                }
            }
            _ => {}
        }
    }

    fn delayed(&self, now: Instant) -> bool {
        !self.manual
            && self
                .pending
                .is_some_and(|(first, _)| now - first >= Duration::from_secs(2))
    }

    fn select(&mut self, now: Instant) -> bool {
        self.started = true;
        if self.manual || self.selected {
            return false;
        }
        if let Some((first, last)) = self.pending {
            // Una escritura sin confirmación no debe cortar vídeo ni entrada.
            let wait = if self.delayed(now) { 2000 } else { 250 };
            if now - last < Duration::from_millis(wait) {
                return false;
            }
            self.pending = Some((first, now));
            self.attempts += 1;
        } else {
            self.pending = Some((now, now));
            self.attempts = 1;
        }
        true
    }
}

pub fn monitor(
    surface: tokio::sync::watch::Receiver<u16>,
    output: tokio::sync::mpsc::Sender<Vec<u8>>,
    voice: Packets,
    demand: tokio::sync::watch::Sender<(u16, u16)>,
    mut consent: tokio::sync::watch::Receiver<u16>,
    notify: impl FnOnce(),
) -> Result<()> {
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry()?;
    let metadata = Rc::new(Cell::new(None));
    let found = metadata.clone();
    let globals = registry
        .add_listener_local()
        .global(move |obj| {
            if obj.type_ == pw::types::ObjectType::Metadata
                && obj.props.and_then(|p| p.get("metadata.name")) == Some("default")
            {
                found.set(Some(obj.to_owned()));
            }
        })
        .register();
    let sink = core.create_object::<pw::node::Node>(
        "adapter",
        &properties! {
            "factory.name" => "support.null-audio-sink",
            "media.class" => "Audio/Sink",
            "node.name" => "Vano",
            "node.description" => "Vano",
            "node.virtual" => "true",
            "object.linger" => "false",
            // El monitor de un sumidero también compite como fuente.
            "priority.session" => "-1",
            "audio.position" => "[ FL FR ]",
            "adapter.auto-port-config" => "{ mode=dsp monitor=true position=preserve }",
        },
    )?;
    let serial = Rc::new(Cell::new(None));
    let ready = serial.clone();
    let _info = sink
        .add_listener_local()
        .info(move |n| {
            if let Some(value) = n.props().and_then(|p| p.get("object.serial")) {
                ready.set(value.parse::<u64>().ok());
            }
        })
        .register();
    let start = Instant::now();
    let (id, default, object) = loop {
        if output.is_closed() {
            return Ok(());
        }
        if let Some(id) = serial.get()
            && let Some(obj) = metadata.take()
        {
            break (id.to_string(), registry.bind::<Metadata, _>(&obj)?, obj);
        }
        ensure!(
            start.elapsed() < Duration::from_secs(2),
            "faltan el altavoz o la metadata de WirePlumber"
        );
        main.loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
    };
    drop(globals);
    // El monitor puede quedarse esperando para siempre (node.linger) si
    // desaparece su destino. Termina la sesión si se pierde cualquiera.
    let lost = Rc::new(Cell::new(false));
    let watch = |proxy: &pw::proxy::Proxy| {
        let flag = lost.clone();
        proxy
            .add_listener_local()
            .removed(move || flag.set(true))
            .register()
    };
    let _sink = watch(sink.upcast_ref());
    let _metadata = watch(default.upcast_ref());
    let route = Rc::new(RefCell::new(Route::default()));
    let source = Rc::new(RefCell::new(Route {
        source: true,
        ..Route::default()
    }));
    let input = source.clone();
    let updates = route.clone();
    let _selection = default
        .add_listener_local()
        .property(move |subject, key, _, value| {
            updates.borrow_mut().update(subject, key, value);
            input.borrow_mut().update(subject, key, value);
            0
        })
        .register();
    // Después del volcado inicial, cualquier cambio de preferencia es manual,
    // incluso si todavía no se ha usado la entrada de Vano.
    let initial = core.sync(0)?;
    let input = source.clone();
    let _synced = core
        .add_listener_local()
        .done(move |id, seq| input.borrow_mut().synced(initial, id, seq))
        .register();
    let out = output.clone();
    // node.linger permite esperar a WirePlumber durante el alta del nodo.
    // Nunca se admite otra fuente si ese serial desaparece.
    let stream = StreamBox::new(
        &core,
        "Vano",
        properties! {
            "media.type" => "Audio",
            "media.category" => "Capture",
            "media.name" => "Vano",
            "node.name" => "VanoMonitor",
            "target.object" => id.as_str(),
            "node.dont-fallback" => "true",
            "node.linger" => "true",
            "stream.capture.sink" => "true",
            "node.latency" => "480/48000"
        },
    )?;
    let mut enc = opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::LowDelay)?;
    enc.set_bitrate(opus::Bitrate::Bits(128_000))?;
    eprintln!(
        "Vano Opus 48 kHz, 10 ms, retardo del códec {} muestras",
        enc.get_lookahead()?
    );
    let mut pcm = [0i16; 960];
    let mut len = 0;
    let mut first = Instant::now();
    let mut seq = 0u32;
    let mut current = surface.clone();
    let listener = stream
        .add_local_listener::<()>()
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            // Una reconexión puede repetir el identificador del visor.
            let state = current.borrow_and_update();
            let epoch = *state;
            let changed = state.has_changed();
            drop(state);
            if epoch < 2 {
                return;
            }
            if changed {
                len = 0;
                let _ = enc.reset_state();
            }
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let chunk = data.chunk();
            let (start, size) = (chunk.offset() as usize, chunk.size() as usize);
            let empty = chunk.as_raw().flags != 0;
            let Some(bytes) = data.data().and_then(|b| b.get(start..)?.get(..size)) else {
                return;
            };
            for frame in bytes.as_chunks::<4>().0 {
                if len == 0 {
                    first = Instant::now();
                }
                pcm[len] = if empty {
                    0
                } else {
                    i16::from_le_bytes([frame[0], frame[1]])
                };
                pcm[len + 1] = if empty {
                    0
                } else {
                    i16::from_le_bytes([frame[2], frame[3]])
                };
                len += 2;
                if len == pcm.len() {
                    let mut packet = [0u8; 1000];
                    if let Ok(n) = enc.encode(&pcm, &mut packet) {
                        let audio = protocol::Audio {
                            surface: epoch,
                            index: seq,
                            age_us: first.elapsed().as_micros().min(65535) as u16,
                            payload: &packet[..n],
                        };
                        let _ = out.try_send(audio.encode());
                    }
                    seq = seq.wrapping_add(1);
                    len = 0;
                }
            }
        })
        .register()?;
    let bytes = self::pcm(2)?;
    stream.connect(
        spa::utils::Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::INACTIVE,
        &mut [spa::pod::Pod::from_bytes(&bytes).context("audio")?],
    )?;
    // Un stream de salida publicado como fuente se activa solo al enlazar
    // un consumidor. Nunca se abre una entrada física de la torre.
    let mic = StreamBox::new(
        &core,
        "Vano",
        properties! {
            "media.class" => "Audio/Source",
            "node.name" => "VanoMic",
            "node.description" => "Vano",
            "node.virtual" => "true",
            "node.latency" => "480/48000",
            "priority.session" => "-1",
        },
    )?;
    let player = Rc::new(RefCell::new((Player::microphone()?, voice)));
    let callback = player.clone();
    let error = Rc::new(Cell::new(None));
    let failure = error.clone();
    let request = Rc::new(Cell::new((0, 0)));
    let enabled = consent.clone();
    let id = request.clone();
    let visible = surface.clone();
    let mut report = Instant::now();
    let _microphone = mic
        .add_local_listener::<()>()
        .process(move |stream, _| {
            let now = Instant::now();
            let (expected, token) = id.get();
            let (player, voice) = &mut *callback.borrow_mut();
            let active = if *visible.borrow() >= 2 && expected == *enabled.borrow() {
                token
            } else {
                0
            };
            if let Err(e) = player
                .receive(active, voice, now)
                .and_then(|_| player.process(stream))
            {
                failure.set(Some(e));
            }
            if report.elapsed() >= Duration::from_secs(5) {
                player.log();
                report = now;
            }
        })
        .register()?;
    mic.connect(
        spa::utils::Direction::Output,
        None,
        StreamFlags::MAP_BUFFERS,
        &mut [spa::pod::Pod::from_bytes(&bytes).context("micrófono")?],
    )?;
    let mut generation = 1u16;
    let mut active = false;
    let mut warning = Some(notify);
    let mut snapshot = None;
    while !output.is_closed() {
        let visible = *surface.borrow() >= 2;
        if visible != active {
            stream.set_active(visible)?;
            active = visible;
        }
        let n = main
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
        ensure!(n >= 0 || n == -4, "PipeWire audio {n}");
        ensure!(!lost.get(), "se perdió la salida de PipeWire");
        if let Some(e) = error.take() {
            return Err(e);
        }
        let state = mic.state();
        ensure!(
            !matches!(state, StreamState::Error(_) | StreamState::Unconnected),
            "micrófono desconectado {state:?}"
        );
        let state_id = consent.borrow_and_update();
        let changed = state_id.has_changed();
        let permission = *state_id;
        drop(state_id);
        let now = Instant::now();
        if changed {
            source.borrow_mut().probe_until = None;
        }
        // Una aplicación que sigue la entrada predeterminada aún no está
        // enlazada. Probar una vez por activación, incluso con la fuente en pausa.
        let listening = matches!(state, StreamState::Streaming);
        let current = if permission >= 2
            && *surface.borrow() >= 2
            && (listening
                || (matches!(state, StreamState::Paused) && source.borrow_mut().probe(now)))
        {
            permission
        } else {
            0
        };
        if changed || current != request.get().0 {
            if current >= 2 {
                generation = generation.wrapping_add(1).max(2);
                request.set((current, generation));
            } else {
                request.set((0, 0));
            }
            demand.send_replace(request.get());
        }
        ensure!(
            !matches!(
                stream.state(),
                StreamState::Error(_) | StreamState::Unconnected
            ),
            "monitor desconectado {:?}",
            stream.state()
        );
        // Espera a que WirePlumber haya enlazado el monitor por serial antes
        // de mover la reproducción. En segundo plano se conserva el silencio.
        let ready =
            route.borrow().started || (active && matches!(stream.state(), StreamState::Streaming));
        let token = request.get().1;
        let mic_ready = {
            let (player, voice) = &mut *player.borrow_mut();
            // En pausa PipeWire no llama a process. Decodificar sin reproducir.
            if !listening && token >= 2 && !voice.is_empty() {
                player.receive(token, voice, now)?;
                player.render(&mut [0; 480 * 4])?;
            }
            source.borrow().started && player.has_signal(token, now)
        };
        let mut refresh = false;
        for (enabled, state, key, value) in [
            (ready, &route, SINK, VANO),
            (mic_ready, &source, SOURCE, MIC),
        ] {
            let mut state = state.borrow_mut();
            if enabled && state.select(now) {
                refresh |= state.attempts > 1;
                eprintln!(
                    "audio {key} intento={} eventos={} inicio_ms={}",
                    state.attempts,
                    state.events,
                    start.elapsed().as_millis()
                );
                default.set_property(0, key, Some("Spa:String:JSON"), Some(value));
            }
            if enabled
                && state.delayed(now)
                && let Some(notify) = warning.take()
            {
                eprintln!("audio {key} sin confirmar, sigue el escritorio");
                notify();
            }
        }
        // Repetir el mismo valor no siempre produce un evento. Una nueva
        // suscripción lee ambas rutas efectivas, sin interpretar el volcado
        // de preferencias guardadas como una elección manual.
        if refresh && let Ok(reader) = registry.bind::<Metadata, _>(&object) {
            let (sink, mic) = (route.clone(), source.clone());
            let listener = reader
                .add_listener_local()
                .property(move |id, key, _, value| {
                    let state = match key {
                        Some(SINK) => &sink,
                        Some(SOURCE) => &mic,
                        _ => return 0,
                    };
                    if id == 0 {
                        let mut state = state.borrow_mut();
                        state.update(id, key, value);
                        eprintln!("audio lectura={} vano={}", key.unwrap(), state.selected);
                    }
                    0
                })
                .register();
            snapshot = Some((listener, reader));
        } else if route.borrow().pending.is_none() && source.borrow().pending.is_none() {
            snapshot.take();
        }
    }
    drop(listener);
    Ok(())
}

pub fn pcm(channels: u32) -> Result<Vec<u8>> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16LE);
    info.set_channels(channels);
    info.set_rate(48000);
    let format = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    Ok(spa::pod::serialize::PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &spa::pod::Value::Object(format),
    )
    .map_err(|e| anyhow::anyhow!("SPA audio: {e:?}"))?
    .0
    .into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEAKER: &str = r#"{"name":"Altavoz"}"#;

    #[test]
    fn eleccion_manual_antes_del_primer_audio_impide_el_cambio() {
        let mut source = Route {
            source: true,
            ..Default::default()
        };
        let now = Instant::now();
        let initial = AsyncSeq::from_seq(7);
        source.synced(initial, 1, initial);
        source.synced(initial, 0, AsyncSeq::from_seq(8));
        assert!(!source.probe(now));
        source.update(0, Some(INPUT), Some(SPEAKER));
        assert!(!source.manual);
        source.synced(initial, 0, initial);
        assert!(source.probe(now));
        assert!(!source.probe(now + Duration::from_secs(2)));
        source.update(0, Some(INPUT), None);
        assert!(!source.probe(now));
        assert!(!source.select(now));
    }

    #[test]
    fn mueve_la_salida_efectiva_con_preferencia_guardada_y_tras_un_recalculo() {
        let mut route = Route::default();
        let now = Instant::now();
        route.update(0, Some(CONFIGURED), Some(SPEAKER));
        route.update(0, Some(SINK), Some(SPEAKER));
        assert!(route.select(now));
        route.update(0, Some(SINK), Some(VANO));
        assert!(!route.select(now));

        route.update(1, Some(CONFIGURED), Some(SPEAKER));
        route.update(0, Some("default.configured.audio.source"), None);
        route.update(0, Some(SINK), Some(SPEAKER));
        assert!(route.select(now));
    }

    #[test]
    fn respeta_que_el_usuario_cambie_o_borre_su_preferencia() {
        let now = Instant::now();
        for (key, choice) in [
            (Some(CONFIGURED), Some(SPEAKER)),
            (Some(CONFIGURED), None),
            (None, None),
        ] {
            let mut route = Route::default();
            assert!(route.select(now));
            route.update(0, Some(SINK), Some(VANO));
            route.update(0, key, choice);
            route.update(0, Some(SINK), Some(SPEAKER));
            assert!(!route.select(now));
            assert!(!route.select(now + Duration::from_secs(3)));
        }
    }

    #[test]
    fn reintenta_en_segundo_plano_si_no_llega_la_confirmacion() {
        let mut route = Route::default();
        let now = Instant::now();
        assert!(route.select(now));
        route.update(0, Some(SINK), Some(SPEAKER));
        assert!(!route.select(now + Duration::from_millis(249)));
        assert!(route.select(now + Duration::from_millis(250)));
        assert!(!route.select(now + Duration::from_millis(275)));
        assert!(route.select(now + Duration::from_secs(1)));
        assert!(!route.delayed(now + Duration::from_millis(1999)));
        assert!(route.delayed(now + Duration::from_secs(2)));
        assert!(!route.select(now + Duration::from_secs(2)));
        assert!(route.select(now + Duration::from_secs(3)));
        route.update(0, Some(SINK), Some(VANO));
        assert!(!route.delayed(now + Duration::from_secs(6)));
        assert!(!route.select(now + Duration::from_secs(6)));
    }

    #[test]
    fn deja_de_reintentar_al_confirmar_o_elegir_manualmente() {
        for (key, value) in [(SINK, VANO), (CONFIGURED, SPEAKER)] {
            let mut route = Route::default();
            let now = Instant::now();
            assert!(route.select(now));
            assert!(route.select(now + Duration::from_millis(250)));
            route.update(0, Some(key), Some(value));
            assert!(!route.delayed(now + Duration::from_secs(3)));
            assert!(!route.select(now + Duration::from_secs(1)));
            assert!(!route.select(now + Duration::from_secs(3)));
        }
    }
}

#[test]
fn la_entrada_respeta_una_eleccion_manual_sin_cambiar_el_altavoz() {
    let mut source = Route {
        source: true,
        ..Route::default()
    };
    let mut sink = Route::default();
    let now = Instant::now();
    let saved = r#"{"name":"Anterior"}"#;
    for route in [&mut source, &mut sink] {
        route.update(0, Some(INPUT), Some(saved));
        assert!(route.select(now));
        route.update(0, Some(SOURCE), Some(MIC));
        route.update(0, Some(SINK), Some(VANO));
        assert!(!route.select(now));
        route.update(0, Some(SOURCE), Some(saved));
    }
    assert!(source.select(now));
    assert!(!sink.select(now));
    for route in [&mut source, &mut sink] {
        route.update(0, Some(INPUT), Some(saved));
        route.update(0, Some(SINK), Some(saved));
    }
    assert!(!source.select(now));
    assert!(sink.select(now));
}
