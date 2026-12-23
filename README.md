> **Copia de lectura.** Vano tal como estaba el 23-12-2026 (main `8bc283e`, versión 117), sin historial, sin la configuración de los agentes y sin rutas ni direcciones personales. Las decisiones del proyecto están en [docs/decisiones.md](docs/decisiones.md). El repositorio de trabajo es privado y aparte. Sin licencia: todos los derechos reservados. Hoy funciona en Linux con KDE Plasma (Wayland); el cliente Android controla Linux.

# Vano

Escritorio remoto en streaming, escrito desde cero en Rust, para los equipos de su usuario:

- **Linux ⇄ Linux.** El mismo programa en cada equipo permite compartir el propio escritorio o controlar otro.
- **Android → Linux.** Un Galaxy S26 Ultra ve y controla el PC. El teléfono no comparte su pantalla.
- **Continuidad en redes malas.** Conexión directa cuando se puede y relé cifrado cuando no. La sesión debe sobrevivir a pérdidas, cambios de red y enlaces largos, por ejemplo de Europa a Chile.

Vano no es un fork. Estudia Lumen, Moonlight, Sunshine y Porta como referencia, sin copiar su código.

## Estado

Los portátiles y el S26 usan una [pantalla virtual a su medida](docs/corte-pantalla.md) en Plasma Wayland. Consulta la [guía de uso diario](docs/uso-diario.md) para instalar la torre y los visores, emparejar equipos y conectar desde fuera de casa. Las decisiones del usuario y el orden de construcción vigente están en [docs/decisiones.md](docs/decisiones.md).

## Diseño

La propuesta de diseño de la fase 1 (19-12-2026) está en [`docs/diseno/`](docs/diseno/):

| Archivo | Contenido |
|---|---|
| [00-resumen.md](docs/diseno/00-resumen.md) | Recomendación en una página |
| [01-requisitos-porta.md](docs/diseno/01-requisitos-porta.md) | 47 requisitos y antecedentes, y el contrato táctil (G01–G15) |
| [02-stack-linux.md](docs/diseno/02-stack-linux.md) | Captura, vídeo, entrada, audio y transporte en Linux |
| [03-android.md](docs/diseno/03-android.md) | Cliente para el S26 Ultra |
| [04-estado-del-arte.md](docs/diseno/04-estado-del-arte.md) | Comparación con otros productos y sus licencias |
| [05-arquitectura-y-plan.md](docs/diseno/05-arquitectura-y-plan.md) | Arquitectura, metas medibles y cortes verticales |

Los enlaces a rutas locales de Porta, Lumen o T3 solo se abren en la torre.

## Configuración

Entorno previsto para el proyecto

- **Linux:** Ubuntu 26.04 con KDE Plasma 6.6 en Wayland, PipeWire, xdg-desktop-portal y libei. Rust estable.
- **GPU:** NVENC en NVIDIA y VA-API en Intel o AMD.
- **Android:** SDK y NDK con un núcleo Rust y una capa mínima en Kotlin.

## Carpeta

- `docs/diseno/`: propuesta de diseño de la fase 1. Donde difiera, manda [docs/decisiones.md](docs/decisiones.md).
- El workspace Rust reúne `protocol`, `session`, `transport`, `media` y `linux`. Este último produce el binario de ambos equipos.
