# Corte 5 · Pantalla del cliente

## Portátiles

Actualiza la torre y los visores Linux con la [guía de uso diario](uso-diario.md). Conserva los vínculos, la llave del portal y el APK del corte 5. El perfil de escritorio Linux cambió. Una pareja de versiones incompatibles se detiene antes de abrir la pantalla.

Al conectar, el visor espera a que Wayland le asigne una salida. Envía el modo físico, la escala fraccionaria de la superficie y el refresco en milésimas de hercio. KWin crea una salida del mismo tamaño físico y KScreen aplica la escala. La imagen ocupa el búfer nativo del visor. La posición del puntero sigue el rectángulo de vídeo presentado.

| Panel | Píxeles | Escala | Refresco del panel | Vídeo preferente |
|---|---|---|---|---|
| Galaxy Book | 2880 × 1800 | 140 % | 120 Hz | HEVC 4:4:4 |
| MSI | 1920 × 1080 | 100 % | 144 Hz | HEVC 4:2:0 |

El vídeo admite hasta 120 fps. En KWin virtual se obtuvieron 60 Hz. El respaldo por CPU pide 30 fps. Mover la ventana a otra salida durante una conexión no renegocia el modo. Al reconectar se vuelve a consultar la pantalla. En un cambio de ruta, el servicio reserva la salida durante 20 segundos para el mismo cliente.

El teclado físico, los atajos, la rueda y los tres botones usan la entrada de KWin. Al perder el foco se sueltan las pulsaciones. Una pulsación sin renovación durante 500 ms termina la sesión del portátil. Para salir usa **Ctrl+Alt+Q**. Con una sola pantalla lógica, las ventanas recuperan su monitor original al desaparecer la salida virtual.

### Gestos locales

El visor solicita `zwp_pointer_gestures_v1` en la conexión Wayland de su ventana. KWin 6.6 procesa los gestos de tres dedos antes de enviarlos a las aplicaciones. Además, cuando Vano está minimizado, el puntero pertenece a otra superficie. Por eso el visor registra también dos gestos en un script temporal de KWin. Este identifica la ventana por proceso y aplicación y se descarga cuando KWin la retira. No instala extensiones ni modifica los escritorios virtuales.

Cuando el visor pierde el foco, sigue decodificando, deja de presentar cuadros y libera la entrada y los atajos. Al volver espera a presentar un cuadro antes de reactivar la entrada. El contador local `pistas` solo avanza cuando Plasma acepta el aviso. Véase [uso diario](uso-diario.md#tres-dedos-en-el-panel-táctil).

## Teléfono

En una instalación nueva sigue la [guía de compilación y alta](corte-s26.md#compilar-e-instalar).

En la torre se requiere Plasma Wayland con PowerDevil, KScreen, scripting de KWin, screencast v2 o posterior y fake-input v6. KWin comprueba la ruta del ejecutable. Si usas el instalador sigue el [alta del teléfono](uso-diario.md#añadir-o-retirar-un-equipo) y conserva la entrada de aplicaciones que gestiona.

Solo para una torre manual sin instalador ni servicio, registra una única entrada para el binario de confianza. Desde la raíz del repositorio, en una terminal de la sesión de Plasma, usa la ruta final del binario.

```sh
bin=$(realpath target/release/vano)
mkdir -p "$HOME/.local/share/applications"
sed "s|@VANO@|$bin|" linux/vano.desktop.in > "$HOME/.local/share/applications/vano.desktop"
kbuildsycoca6
"$bin" permitir-movil 192.168.4.27:48372
```

Sustituye la IP por la de la torre. Si ya existe la entrada, guarda una copia fuera de applications antes de actualizarla. Desde otra sesión usa el entorno completo de kded6, incluido XDG_MENU_PREFIX. Para desinstalar, restaura la entrada anterior o retira la que acabas de crear y repite kbuildsycoca6.

Elige **⋮ → Escala del escritorio** en la ficha y luego toca la ficha para conectar. El 250 % inicial deja 576 × 1248 puntos lógicos en 1440 × 3120. El 200 % deja 720 × 1560 y el 275 % deja 524 × 1135. Chrome normal en Wayland comunicó un mínimo de 500 × 143 y mantuvo 500 de ancho al pedirle 200. Al 300 % solo habría 480. El teléfono recuerda la escala por huella hasta que se olvida el equipo. Se conservan el tema y el modo de escritorio de Plasma.

## Qué controla la torre

Después de validar el vínculo y la geometría, Vano pide a PowerDevil que inhiba el reposo de la sesión y la pantalla. Despierta los monitores por DPMS. La inhibición pertenece a la conexión D-Bus y desaparece al terminar el proceso. No se desactiva el bloqueo de seguridad.

El teléfono comunica píxeles de la ventana inmersiva, densidad, giro y escala de escritorio. HEVC 4:2:0 requiere lados pares. KWin crea una salida efímera con `stream_virtual_output` a escala uno. KScreen aplica la escala una vez, agrupa los monitores encendidos como réplicas sin cambiar el modo de cada uno y relee la configuración. El anfitrión verifica además el rectángulo lógico de KWin. Los monitores de proporción distinta pueden mostrar bandas. La imagen que recibe Android ocupa la superficie nativa. El botón del teclado respeta los recortes de cámara.

La entrada absoluta y el texto llegan por `org_kde_kwin_fake_input`. Se requiere que KWin confirme la única salida lógica y el foco para el teclado. Ante un cambio de topología se retira el control. Sin las dos interfaces del archivo de aplicaciones la sesión falla. Ambos tipos de cliente usan esta vía sin pedir una fuente al portal. Solo el móvil envía texto Unicode y cambios de orientación.

Un script efímero de KWin recuerda las ventanas y los paneles de la principal. Ajusta las ventanas visibles al espacio disponible, respetando tamaños mínimos, maximización y pantalla completa. Al desaparecer la salida, KWin recupera el perfil de los conectores anteriores. El script devuelve las ventanas y los paneles incluso si Vano ya no está. Reintenta durante un máximo de dos segundos sin bloquear el cierre. No puede obligar a una aplicación a aceptar una geometría ni restaurar una ventana cerrada o una pantalla desconectada.

## Girar el teléfono

Usa el teléfono a pantalla completa. Si se fuerza una ventana flotante o dividida de otras dimensiones durante la sesión, la conexión se cierra. Al cambiar entre vertical y horizontal, Android mide la superficie nueva y espera 120 ms para evitar tamaños intermedios. Envía su ancho y alto en píxeles con el siguiente número de superficie. Cada entrada móvil lleva la generación a la que corresponde. El anfitrión descarta paquetes atrasados antes de tocar el estado de las teclas.

KScreen alterna entre la transformación normal y la de 90° en la misma salida. KWin vuelve a calcular el área de trabajo. PipeWire puede entregar un último cuadro con el tamaño anterior. Vano espera la nueva geometría, crea el codificador correspondiente y empieza por un cuadro clave. Se conserva la conexión y la generación de audio. El teléfono cancela los gestos y el teclado pendiente y acepta entrada después de presentar la nueva imagen. Al ir a Inicio se suspenden tanto el audio como el vídeo.

## Si se interrumpe el Wi-Fi

Una pausa breve en la misma red conserva la sesión. Tras unos 550 ms sin paquetes, el teléfono congela la imagen, avisa que está esperando y cancela los gestos. Una imagen estática por sí sola no activa este aviso. La torre suelta botones y teclas al cumplirse 500 ms sin renovar la pulsación. Una liberación tardía sigue ordenando los movimientos posteriores.

Los envíos de vídeo iniciados terminan en su flujo fiable. Al volver el enlace, el teléfono descarta los cuadros anteriores y solicita una nueva generación que empieza por un cuadro clave. El aviso desaparece al presentarlo. Un toque enviado antes de que el teléfono detecte la pausa puede llegar tarde, antes de la nueva generación. Si la imagen se congela, evita repetir la acción hasta que vuelva.

Para evitar que el sonido ocupe toda la ventana de congestión, la torre deja de enviar datagramas de audio tras 180 ms sin acuses de QUIC. AAudio sigue abierto. Opus compensa pérdidas breves y, tras 180 ms sin sonido, se reproduce silencio hasta reunir tres bloques actuales de 10 ms.

La sesión móvil tiene un plazo de inactividad QUIC de 12 s y un límite de 12 s para los envíos de vídeo. Un cambio de red o de ruta puede cerrar la conexión. Para probar interrupciones sin cambiar la red del equipo, usa un intermediario UDP de laboratorio que descarte los paquetes en ambos sentidos durante 1, 3 y 6 s. Comprueba que se conserva el audio, se libera un arrastre y vuelve el control. Prolonga el corte hasta 15 s para comprobar el cierre y la restitución del escritorio.

## Comprobaciones

Ejecuta `cargo test --workspace --locked`, `cargo test -p media --lib nvenc -- --ignored --nocapture` con las GPU compatibles y `node --test linux/src/workspace/desktop.test.js`. Para ensayar el escritorio usa una sesión desechable de KWin con bus, PowerDevil, Plasma, PipeWire, caché y datos privados. Apaga sus monitores de prueba mediante DPMS, anota las geometrías y la salida principal y compara `kscreen-doctor -j` antes y después de cerrar, cortar el enlace o matar el anfitrión. Comprueba también el foco, el texto y los paneles.

En el laboratorio el modo virtual ofrece 60 Hz. GStreamer recibió 120 cuadros en unos 2,2 s con negociación libre. Al exigir BGRx en memoria del sistema como Vano bajó a unos 34 fps, incluso sin codificador ni red. Las estadísticas separan entregas con copia nueva de los reenvíos de refinamiento. Con DMA-BUF lineal y NVENC, una sonda sin red entregó 300 cuadros nuevos a 58 fps. Esta medición no identifica por sí sola el límite del teléfono físico. La fuente no negoció 120 Hz. NVENC codificó una señal sintética AV1 de 1440 × 3120 a más de 60 fps. Falta medir decodificación, calidad y latencia en el S26. La sesión sigue usando HEVC a 45 Mb/s.

En NVIDIA se ofrecen primero los modificadores DRM que admite EGL. La torre espera al productor y copia la imagen a la superficie CUDA de NVENC antes de devolver el DMA-BUF a PipeWire. Si falla, prueba DMA lineal y después memoria compartida. En el registro, `dma=Some(300000000e08014)` identifica un modificador de NVIDIA, `Some(0)` el lineal y `None` la memoria compartida.

Una fuente sintética de PipeWire con dos DMA-BUF reales de NVIDIA a 1440 × 3120 produjo 300 cuadros en el receptor de laboratorio, con 299 cambios, 59,1 fps y 0,70 ms de copia media. El ensayo incluye NVENC y excluye red, composición de KWin y presentación en el teléfono. Al simular un plano incompatible durante la captura, se renegoció memoria compartida y se decodificaron los 300 cuadros.
