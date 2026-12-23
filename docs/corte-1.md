# Probar Vano en Linux

Esta guía de alta sigue vigente para el [corte nativo](corte-nativo.md).
El primer corte usaba H.264 a 1280 × 720 y solo el botón izquierdo. Actualiza
ambos binarios a la vez. Los vínculos se conservan. Hace falta una terminal
en cada equipo.

## Compilar en la torre

En el worktree de desarrollo, con Rust estable (probado con 1.100) y Cargo,
hacen falta `libva-dev`, `libsystemd-dev`, un compilador de C, pkg-config, libclang y las cabeceras de
PipeWire, libei, libeis, FFmpeg, Vulkan y libplacebo. En Ubuntu 26.04 se usan
`libpipewire-0.3-dev`, `libei-dev`, `libeis-dev`, `libavfilter-dev`,
`libavformat-dev`, `libavcodec-dev`, `libavutil-dev`, `libvulkan-dev` y
`libplacebo-dev`, además de `libwayland-dev` y `libxkbcommon-dev`. La torre
necesita CUDA, hwupload_cuda de FFmpeg y los codificadores hevc_nvenc y
h264_nvenc. Para importar DMA-BUF de NVIDIA se usan `libegl-dev`, `libgbm-dev`
y las cabeceras del SDK de CUDA en `$CUDA_HOME/include` o en
`/usr/local/cuda/include`. Para `/usr/include/cudaEGL.h`, compila con
`CUDA_HOME=/usr`. Si falta la cabecera, Cargo avisa y se compila solo el
respaldo lineal y de memoria compartida. Con el SDK, el ejecutable necesita
`libEGL.so.1` y `libgbm.so.1` en torre y visor. El visor requiere
Wayland, Vulkan e Intel VA-API. Los dos equipos necesitan las bibliotecas
dinámicas del mismo ejecutable.

```sh
cargo build --release --locked --bin vano
cargo test --workspace --locked
cargo test --locked -p media --lib nvenc_vaapi_y_cpu -- --ignored
```

La última prueba necesita las dos GPU de la torre. Copia el binario
`target/release/vano` y el instalador `linux/instalar.sh` a un directorio privado
y temporal del portátil como `./vano` y `./linux/instalar.sh`. Comprueba
que `sha256sum` coincide en ambos y que `ldd` resuelve las bibliotecas.
En los ejemplos se ejecuta `./vano` desde el directorio que lo contiene.

## Alta y conexión

Usa en ambos extremos la misma IPv4 privada de la torre y un puerto UDP libre,
por ejemplo `192.168.4.27:48372`. Cambia el ejemplo si cambió la IP. Vano
elige una interfaz física directamente conectada a la subred. Una VPN o el
cortafuegos pueden impedirlo. La prueba local admite también `127.0.0.1`.

1. En la torre ejecuta `./vano emparejar permitir 192.168.4.27:48372`.
2. En el Galaxy Book ejecuta `./vano emparejar conectar 192.168.4.27:48372`.
3. Compara **ambas** huellas SHA-256 completas entre las dos pantallas.
   La línea Torre debe coincidir con Torre y Visor con Visor. Si coinciden,
   escribe `aprobar` en ambas terminales antes de dos minutos. Si discrepan,
   cancela con Ctrl+C. Comprueba «Vínculo guardado» en los dos equipos.
4. Instala el mismo binario en la torre y el portátil con la [guía de uso diario](uso-diario.md). KWin comprueba la ruta declarada en la entrada de aplicaciones de la torre.
5. Abre **Vano** en el portátil. Para una sesión manual, detén antes el servicio de la torre y usa `~/.local/bin/vano permitir 192.168.4.27:48372` y `~/.local/bin/vano conectar 192.168.4.27:48372` en cada extremo. Al terminar reactiva el servicio.
6. En la ventana del Galaxy Book mueve el puntero y prueba un clic inocuo,
   por ejemplo cambiar de pestaña en un editor con dos documentos vacíos.
   Comprueba las cuatro esquinas del vídeo. La imagen debe ocupar
   toda la pantalla, incluidos los bordes.

## Terminar o retirar acceso

- Sal del visor con **Ctrl+Alt+Q**. Escape llega al escritorio remoto.
  También puedes escribir `cerrar` o pulsar Ctrl+C en una terminal de Vano.
  Cada escucha manual admite un intento. Repite el paso 5 para volver.
- Para retirar el acceso al escritorio escribe `revocar` en la terminal de la
  torre. En reposo usa `./vano revocar permitir "Galaxy Book"` con el nombre
  de `./vano equipos`. Se retira solo ese vínculo. Para borrar también la llave
  del portal usa `./vano olvidar-portal`. KDE conserva su propio registro
  del permiso hasta retirarlo en su configuración. Para borrar el
  vínculo local en el portátil usa `./vano revocar conectar`. La revocación
  de un lado no modifica los archivos del otro.
- Si el alta se interrumpe a mitad de la confirmación y solo un lado la
  guardó, revoca ese vínculo y vuelve a empezar. Termina los dos procesos
  y elimina el directorio temporal que hayas usado en el portátil.

`./vano identidad` muestra la huella local. Cada instalación genera su clave
Ed25519 y certificado en `$XDG_STATE_HOME/vano` (por defecto
`~/.local/state/vano`). El directorio es privado, modo 0700, y los archivos
son 0600. La clave se protege con permisos del sistema de archivos. No copies
ese estado a otro equipo. La torre admite varios clientes y una sesión a la vez.
El alta y el acceso tienen protocolos QUIC distintos. El acceso verifica los
dos certificados fijados por huella en TLS 1.3, sin reanudación ni 0-RTT.
La torre conserva la llave de las versiones anteriores en el archivo
`portal` del mismo directorio, con modo 0600. La salida virtual no la usa.

## Ensayos sin escritorio

El patrón y la comprobación funcionan sin ventana ni portal. Ambos equipos
verifican el modo antes de permitir captura o entrada. En modo escritorio
`conectar` crea primero la ventana para consultar el refresco. El clic de
prueba solo cambia una franja del patrón. La torre habilita la entrada tras
enviar el primer cuadro. Antes del clic, el visor comprueba el movimiento.
Para dos procesos locales, asigna a cada terminal un `XDG_STATE_HOME`
temporal distinto con `export XDG_STATE_HOME="$(mktemp -d)"` **antes** del
alta y usa `127.0.0.1:48372` en las dos. Conserva esa variable en cada
terminal hasta terminar el ensayo y retira ambos directorios de prueba.

Tras el alta, usa en la torre `./vano patron 127.0.0.1:48372` y en el visor
`./vano comprobar 127.0.0.1:48372 300`. Para hacerlo por LAN sustituye la
dirección por la de la torre. Verifica la respuesta al clic y que la franja
alterna en cada cuadro. Un cierre antes del plazo hace fallar el diagnóstico.

Sin red, genera la muestra en la torre con `./vano muestra > patron.vano`.
En el visor usa `./vano verificar < patron.vano` para comprobar 120 cuadros,
los cambios de huella SHA-256 de luminancia y la importación VA-API en Vulkan.
Tras tres bytes de perfil (códec, fps, Mbps), cada cuadro lleva un tamaño
de cuatro bytes en orden de red y una unidad HEVC o H.264.
Solo usa muestras propias. Si falla VA-API, añade `--cpu` al final de
`verificar`, `comprobar` o `conectar`. Este modo queda marcado en el registro
y la ventana sigue necesitando Vulkan.

## Interpretar los registros

Cada cinco segundos se imprimen el acumulado de cuadros y, para esa ventana,
fps, bytes de vídeo, medias por etapa en microsegundos, RTT de Quinn, máxima
cola local observada, máximo intervalo entre cuadros y copias de imagen.
Los tiempos son locales. No se restan los relojes de ambos equipos.

- La torre copia cada captura BGRx o BGRA de PipeWire (14 745 600 bytes)
  a un AVFrame propio. Si se reemplaza antes de codificar, la copia también
  cuenta. Hay una subida a CUDA por cuadro enviado. Se miden la última copia,
  la subida sin reducción, NVENC y la espera con envío.
- Solo se conserva la última captura pendiente. El canal de salida tiene un
  lugar. Se lee su ocupación tras enviar. El vídeo viaja en flujos fiables
  unidireccionales, uno por cuadro, con dos concurrentes y 4 MiB por cuadro.
  El receptor consume en orden sin cola de aplicación adicional. Los clics
  y la rueda viajan por un flujo fiable con coordenadas. También son fiables
  las teclas físicas. Los movimientos viajan por datagramas. La pulsación
  se renueva cada 100 ms. A los 500 ms sin renovar se cierra la sesión.
- El visor mide lectura del flujo desde su aceptación, decodificación,
  presentación o lectura de prueba. La ventana importa VA-API por DRM PRIME
  en Vulkan sin descargar los planos a CPU. Con VA-API, `comprobar` lee 64
  píxeles por cuadro por Vulkan. Solo `verificar` descarga además el cuadro
  para calcular la huella de luminancia. El modo CPU con ventana cuenta una
  subida por cuadro. Los contadores excluyen copias internas del
  controlador, la memoria de los paquetes comprimidos y las colas de QUIC.
- El tiempo del clic sintético termina en la comprobación del cuadro
  decodificado. La latencia del escritorio y de la pantalla física se debe
  medir por separado. El escritorio estático puede no producir cuadros.
