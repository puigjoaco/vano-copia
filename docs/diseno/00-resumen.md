# 00 · Un escritorio remoto para tres Linux y un Galaxy S26 Ultra

**Propuesta del 19 de diciembre de 2026.** Empezar desde cero en Rust. El mismo programa en cada Linux permite compartir o controlar. Android solo controla Linux. Primer corte en LAN, desde el Galaxy Book ver la torre, hacer clic, comprobar el cambio y revocar el acceso. Después invertir los papeles sin reinstalar. Análisis del código de Lumen y [plan](05-arquitectura-y-plan.md).

## Lo que decide la experiencia

- **Tacto.** Toque breve para clic izquierdo, mantener un dedo para derecho. Dos toques hacen doble clic al soltar el segundo. Si se mantiene o se mueve el segundo, iniciar arrastre sin clic previo. Poder cambiar de dedo sin soltar el objeto. [47 requisitos y casos límite](01-requisitos-porta.md).
- **Pantalla.** El S26 declara Android 17, 1440×3120, 600 dpi y hasta 120 Hz. Empezar al 200 % de escala. Ajustar Chrome al conectar y girar. Restaurar ventanas al salir. Con monitores físicos encendidos y en espejo la sesión es visible en la habitación. [Inventario móvil](03-android.md) y [P01–P08](01-requisitos-porta.md).
- **Internet.** Ruta directa verificada, Tailscale opcional para recuperar una IP que cambió y relé cifrado solo si se autoriza. Conservar el escritorio al cambiar de red sin repetir clics. [N02–N05](01-requisitos-porta.md).

## Base técnica y prueba de éxito

Los tres Linux usan Ubuntu 26.04.1 y KDE Wayland 6.6.7. Propongo portal, PipeWire, EIS/libei y KWin para pantalla virtual. NVENC en la RTX 4090 y VA-API en Intel o AMD según soporte. H.264 inicial, HEVC y AV1 por medición. Opus, micrófono virtual y cámara a demanda. QUIC con Quinn y rustls, control fiable, vídeo por datagramas y paridad adaptativa. Android con MediaCodec y AAudio. [Alternativas y riesgos](02-stack-linux.md).

Con 220 ms de ida y vuelta, 8 Mb/s totales hacia el cliente y 1 % de pérdida, buscar respuesta remota visible ≤320 ms en el 95 % de los movimientos, congelación ≤1 % y recuperación de ráfaga ≤800 ms en el 95 % de los casos. Son metas pendientes de [medición](05-arquitectura-y-plan.md) frente a [Moonlight y Sunshine](04-estado-del-arte.md).

## Decisiones abiertas

**Vano**, Umbral o Lejano. Repositorio privado inicialmente y licencia por decidir. KDE primero, GNOME y acceso antes de iniciar sesión por separado. Confirmar primer corte, relé y si se admite una capa mínima Kotlin. Conservar todo el código propio en Rust salvo autorización. Los riesgos principales son permisos persistentes, restauración de pantalla, copias entre GPU, calor a 120 Hz y redes con NAT restrictiva. [Decisiones y mitigaciones](05-arquitectura-y-plan.md).
