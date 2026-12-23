# Decisiones de Vano

Vano es un escritorio remoto escrito desde cero en Rust.

- **Linux.** Un solo ejecutable que envía y recibe.
- **Android.** Una app cliente que solo controla Linux.

El repositorio es `puigjoaco/vano`, privado.

## Decisiones

Estas decisiones prevalecen sobre las propuestas de `docs/diseno/` donde difieran, salvo lo que se indica como pendiente.

- **Código propio.** Estudia Lumen (BSD-2), Moonlight, Sunshine y Porta (GPL-3) sin copiar código, recursos ni pruebas. La licencia de Vano sigue pendiente.
- **Plataformas.** Primero Linux ⇄ Linux con el mismo programa. En la segunda etapa, Android → Linux desde el Galaxy S26 Ultra. Linux → Android queda fuera. Pendiente, con valor propuesto: KDE Plasma Wayland primero y GNOME después.
- **Kotlin mínimo.** Usa Rust por defecto para el núcleo, el protocolo y el reconocedor de gestos. Limita Kotlin a lo que Android exija. El diseño prevé Activity, IME, superficie, MediaCodec, permisos y servicio en primer plano. Véanse `docs/diseno/03-android.md` y la sección 6 de `docs/diseno/05-arquitectura-y-plan.md`.
- **Conexión directa.** Usa LAN o una IP verificada. Con el eero ya funciona por 5G y otras redes. Reserva Tailscale para localizar una IP que cambió. No construyas ni uses un relé sin una nueva decisión del usuario. Si falla la ruta directa, reevalúala con él. No uses infraestructura de terceros sin su autorización.
- **Reenvíos del eero.** Solo queda Vano (UDP 48372) hacia la torre. Wake PC (UDP 40009) se borró el 21-12-2026: Vano no lo usa. No abras otros puertos sin su autorización.
- **Portapapeles.** Durante la sesión, permite copiar y pegar texto e imágenes en ambos sentidos sin pasos adicionales. Conserva las demás salvaguardas de K04 y de la sección 4 de `docs/diseno/02-stack-linux.md`. Usa un identificador contra bucles y un límite de tamaño adecuado para imágenes. No guardes historial, sobrescribas una selección más nueva ni sincronices secretos marcados por el gestor de contraseñas.
- **Inicio de sesión (SDDM, V16).** Está aprobado escribir la clave a distancia tras un reinicio. El diseño sitúa este trabajo después de los cortes 4 y 7 y prevé un componente con permisos de administrador.

## Requisitos heredados de Porta

Las reglas del proyecto anterior del usuario (requisitos A01, A08 y P04 de `docs/diseno/01-requisitos-porta.md`):

- los monitores físicos siguen encendidos durante una sesión;
- micrófono y cámara del cliente habilitados por defecto en cada conexión, con interruptores independientes;
- un solo altavoz y un solo micrófono de Vano. Una sola cámara virtual es la propuesta de `docs/diseno/02-stack-linux.md`, que mantiene v4l2loopback como opción.

## Orden de construcción

Tras la prueba de la torre con el Galaxy Book, el corte nativo aprobado ocupa el segundo lugar y el S26 se incorpora en el tercero. Adelanta la parte del teléfono del corte 5 antes del 4. Este orden prevalece sobre `docs/diseno/00-resumen.md`.

1. Torre → Galaxy Book en LAN: ver, mover y hacer clic con el mismo binario.
2. Nativo y completo: DP-3 a 2560×1440, pantalla completa, HEVC 4:4:4 con respaldo H.264, teclado físico, atajos, tres botones, rueda y liberación segura.
3. S26 Ultra como cliente en LAN, con el contrato táctil G01–G06 y G13, IME con Unicode y sonido.
   - **5, teléfono.** Pantalla virtual a la medida, escala por equipo, giro y ajuste de ventanas. Véase [corte-pantalla](corte-pantalla.md).
   - **6 y 8, uso diario.** Para usar Vano por 5G y otras redes externas e instalarlo en el Galaxy Book, el MSI y el S26, se adelantaron los siguientes componentes.
     - el servicio de la torre con varios equipos emparejados;
     - las rutas LAN y pública con el reenvío manual de UDP 48372, y Tailscale solo para redescubrir la IP;
     - la tasa adaptable y la reserva para reconectar;
     - el códec según el visor;
     - los instaladores.

     Véase [uso-diario](uso-diario.md). De esos cortes quedan, entre otros, FEC, recuperación de referencias, relé (en pausa), pruebas con perfiles WAN, comparación, actualización automática, GNOME y SDDM.
4. Invertir papeles: el Galaxy Book emite a la torre y el MSI entra y sale.
5. Pantalla del cliente en los portátiles. Hasta entonces el Galaxy Book conserva el portal y DP-3.
6. Distancia y conmutación: rutas guardadas, reanudación, FEC, relé (en pausa) y comparación con Moonlight y Sunshine.
7. Llamadas y comodidad: micrófono, cámara y portapapeles.
8. Despliegue.

Los criterios de aceptación de cada corte están en `docs/diseno/05-arquitectura-y-plan.md`, sección 5.

## Requisitos y pruebas

- La semántica táctil de `docs/diseno/01-requisitos-porta.md` (G01–G05) prevalece sobre cualquier simplificación.
- Las comodidades aceptadas están en `docs/diseno/06-comodidades.md` (V01–V23). Antes de implementar una, lee sus citas en `docs/referencias/comodidades-porta.md`.
- No afirmes que Vano es mejor que otro producto sin las mediciones de `docs/diseno/05-arquitectura-y-plan.md`, sección 4.
- Una prueba en vivo que pida un permiso del portal requiere que el usuario lo acepte en su pantalla. Pídeselo con el paso exacto y no intentes esquivar el diálogo.
- Prueba en loopback o en equipos libres. No cambies la red general del usuario para simular pérdidas: usa enlaces aislados.
- En todo laboratorio con red privada y `bwrap` (KWin, netem, el AVD), crea primero la red con `unshare -Urnm` y, dentro, `ip link set lo up`, `dbus-run-session` y, si mides con netem, `tc`. Corre después sus procesos (KWin, el emisor, el visor o el emulador) en un mismo `bwrap` sin `--unshare-net`, para que compartan esa red. `ip link set` y `tc` no pueden cambiar la red dentro de `bwrap`: si la medición cambia netem durante la prueba, manda las órdenes desde fuera, por ejemplo por un socket Unix. Si `dbus-run-session` queda fuera del `unshare`, KWin no alcanza el bus por la diferencia de UID. Dale a `bwrap` un `/dev` mínimo (`--dev /dev`) con solo los nodos que use la prueba (`/dev/dri/…`; con NVENC, `/dev/nvidia0`, `/dev/nvidiactl` y `/dev/nvidia-uvm`; con el AVD, `/dev/kvm`), sin `/dev/video*`, para no abrir la cámara virtual real.
- Antes de un ensayo de vídeo continuo con una fuente PipeWire de laboratorio propia, comprueba que entregue 2 s de cuadros a un receptor aparte: `timeout 10 gst-launch-1.0 -q pipewiresrc target-object=<nombre del nodo> stream-properties="props,media.type=Video,media.category=Capture,media.role=Screen" num-buffers=<cuadros de 2 s> ! fakesink` termina con 0 solo si llegan. Sin esas propiedades, WirePlumber responde «target not found».
- Para medir el audio de un sink de laboratorio, graba con `pw-cat -r -v --raw --sample-count <cuadros> --target 0 -P '{ node.name=<sonda> stream.capture.sink=true }' <archivo>` y, cuando `pw-link -i` muestre los puertos de la sonda, enlaza tú el monitor: `pw-link <sink>:monitor_FL <sonda>:input_FL` y lo mismo con `FR`. Con `--target <sink>`, WirePlumber respondió «defined target not found». En PipeWire 1.6.2, `pw-cat -r` termina con 1 aunque complete `--sample-count`: valida la grabación por esos cuadros, por el paso «paused -> streaming» sin errores en su salida y por un tono de control.
