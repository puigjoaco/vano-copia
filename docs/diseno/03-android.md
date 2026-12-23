# 03 · El Galaxy S26 Ultra como cliente

**Solo Android → Linux.** Ver y controlar el PC, escuchar su audio y ofrecer micrófono y cámara del teléfono cuando se autoricen. El teléfono no ofrece su escritorio. No requiere ADB para usar el producto. Alcance de Análisis del código de Lumen y requisitos G01–G15, K01–K04 y A01–A10 de [01-requisitos-porta.md](01-requisitos-porta.md). Las decisiones siguientes son propuestas.

## Lo que declara este teléfono

Consultas del 19 de diciembre de 2026 mediante `adb-telefono` con conexión preexistente. Sin desbloqueo, cambios de configuración, instalación ni activación de sensores. Se omitieron identificadores y direcciones.

| Origen de lectura | Resultado |
|---|---|
| `getprop ro.product.model`, `ro.build.version.release`, `ro.build.version.sdk` y `ro.soc.model` | SM-S948B, Android 17, API 37, SM8850. |
| `wm size` y `wm density` | 1440 × 3120 y 600 dpi de configuración. La cifra de Android se usa para una política de escala, no como medida física de píxeles por pulgada. |
| `dumpsys display`, pantalla integrada | Modos 1440×3120, 1080×2340 y 720×1560 a unos 120 y 60 Hz. En la consulta el ritmo de render era aproximadamente 60 Hz y figuraba soporte de refresco adaptativo. El vsync interno indicado de 240 Hz no demuestra presentación de 240 imágenes distintas. |
| `getprop ro.media.xml_variant.codecs` | `_canoe_v2`. El archivo del fabricante `/vendor/etc/media_codecs_canoe_v2.xml` especifica las variantes siguientes. |

| Vídeo | Componentes no seguros declarados para contenido ordinario | Evidencia en XML del dispositivo |
|---|---|---|
| AVC / H.264 | `c2.qti.avc.decoder` y `c2.qti.avc.decoder.low_latency` | Líneas 138, 156, 168 y 172 |
| HEVC / H.265 | `c2.qti.hevc.decoder` y `c2.qti.hevc.decoder.low_latency` | Líneas 194, 213, 224 y 230 |
| AV1 | `c2.qti.av1.decoder` y `c2.qti.av1.decoder.low_latency` | Líneas 322, 341, 351 y 356 |

En las tres variantes de baja latencia aparece `low-latency` y un punto de rendimiento 3840×2160 a 120. **Son declaraciones del proveedor.** No se ejecutó MediaCodecList dentro de una aplicación, ni se decodificó un flujo. Los [puntos de rendimiento de Android](https://developer.android.com/reference/android/media/MediaCodecInfo.VideoCapabilities) pueden faltar y presuponen un códec activo. No prueban formato vertical, 4:4:4, latencia, sostenibilidad térmica ni operación con captura de cámara.

## Elección de interfaz y frontera Rust

| Opción | A favor | Coste y condiciones |
|---|---|---|
| Núcleo Rust en `cdylib`, Activity y servicios Android mínimos en Kotlin, Compose para pantallas y controles | Acceso directo a [MotionEvent](https://developer.android.com/reference/android/view/MotionEvent), [InputConnection](https://developer.android.com/reference/android/view/inputmethod/InputConnection), [MediaCodec](https://developer.android.com/reference/android/media/MediaCodec), permisos y [ciclo de vida](https://developer.android.com/guide/components/activities/activity-lifecycle). Vista de vídeo independiente de la recomposición. | Incluye código propio en Kotlin. Es una excepción explícita que necesita aceptación si «todo en Rust» es literal. El flujo multimedia debe evitar objetos y copias por cada fragmento. |
| Rust con [android-activity](https://crates.io/crates/android-activity), APIs NDK, JNI y [egui](https://crates.io/crates/egui) o [Slint](https://crates.io/crates/slint) | Mantiene en Rust la UI y la lógica propia, permite compartir componentes y tener una sola máquina de estados. | Habrá que integrar IME, accesibilidad, permisos, servicios, superficies y callbacks Android con interfaces NDK o Java. Riesgo de necesitar adaptadores de plataforma. Revisar licencias de Slint y soporte de IME y composición de ambas opciones en el dispositivo. |
| [JNI](https://crates.io/crates/jni) directo frente a [UniFFI](https://crates.io/crates/uniffi) | JNI permite controlar vidas y lotes. UniFFI puede reducir código de enlace para estado, errores y órdenes poco frecuentes. | Propuesta de elegir JNI para la primera integración y probar UniFFI solo si simplifica el plano de control. No transportar cuadros crudos ni cruzar la frontera por píxel, paquete o muestra de audio. |

**Recomendación condicionada.** La opción de menor riesgo para la experiencia táctil es la primera si se admite la capa Kotlin. Hasta que se confirme esa excepción, la planificación respeta Rust para todo el código propio con la segunda opción. En ambas, Rust posee identidad, protocolo, recuperación, control de calidad, reloj, gesto, cursor y pruebas. Android aporta eventos, superficies y acceso al sistema. Compartir los contratos con el cliente Linux. No mantener dos reconocedores de gestos.

Versiones observadas en el registro público durante la fase 1, sin congelar dependencias, jni 0.22.5, uniffi 0.33.0, android-activity 0.6.2, egui 0.38.1 y Slint 1.19.1, enlazadas en la tabla. Como señal de mantenimiento, el índice local de crates.io registró publicaciones de jni 0.22.4 el 16-03-2026, android-activity 0.6.1 el 24-03 y Slint 1.19.1 el 24-11. Las diferencias con la consulta pública reflejan instantáneas distintas. Falta validar compatibilidad conjunta con Android 17 y la herramienta de empaquetado.

## Vídeo con plazos acotados

Propuesta de implementación basada en [MediaCodec](https://developer.android.com/reference/android/media/MediaCodec), [KEY_LOW_LATENCY](https://developer.android.com/reference/android/media/MediaFormat#KEY_LOW_LATENCY), [VideoCapabilities](https://developer.android.com/reference/android/media/MediaCodecInfo.VideoCapabilities) y [Surface.setFrameRate](https://developer.android.com/reference/android/view/Surface).

1. Enumerar decodificadores por MIME, aceleración, perfil y nivel. Comprobar ancho y alto alineados, tasa y punto de rendimiento, `FEATURE_LowLatency` y modo adaptativo. Probar 1440×3120 y 3120×1440 por separado. Si una orientación falla, negociar otra geometría de codificación y rotar la presentación con su matriz inversa de entrada. Evitar fijar el nombre de Qualcomm como requisito.
2. H.264 SDR 4:2:0 para validar 60 fps. En la torre evaluar HEVC como primera elección operativa y AV1 como alternativa de bajo caudal. Comparar los tres a igualdad de límite total, contenido y temperatura. Iniciar sin B ni anticipación larga. No ofrecer 4:4:4 en móvil sin demostrar la cadena completa.
3. Entregar unidades de acceso completas y parámetros de códec a MediaCodec mediante una cola limitada y un hilo de códec. Solicitar baja latencia si la variante lo permite. Decodificar directamente a la `Surface` visible de un SurfaceView o equivalente NDK, sin leer YUV a CPU para pintar. Liberar salidas obsoletas sin presentar. No desechar a ciegas referencias que necesite el decodificador.
4. Pedir a la superficie que consume el compositor 60 o 120 Hz según flujo y ritmo estable. Es una indicación al sistema. No fuerza el modo ni limita al productor. Medir tasa registrada, cuadros realmente distintos, repeticiones e intervalos de presentación. Un periodo nominal a 120 Hz es 8,33 ms y a 60 Hz es 16,67 ms, por cálculo. Aceptar 120 solo si reduce la cola y no degrada voz, batería o estabilidad.
5. Mantener una sola versión activa de formato y superficie. En giro, guardar los permisos y silencios, cancelar gestos antiguos y confirmar el nuevo lienzo solo con geometría e imagen válidas. Si falla la reconfiguración, recrear decodificador y solicitar imagen independiente dentro de la misma sesión. Nunca hacer depender la sesión de una referencia a la Activity destruida.

**Límites de calidad y energía propuestos.** Comparar durante 20 minutos por perfil, con y sin codificación simultánea de cámara autorizada, alternando orden y temperatura inicial. Registrar caída de rendimiento, energía por minuto, cuadros tardíos y latencia. Comparar nativo a 60 y 120, 1080×2340 y 720×1560. Preservar el tamaño del escritorio lógico. Primero reducir presupuesto de cámara y fps de escritorio si el coste térmico o la conexión lo exigen. Mantener prioridad de voz, control y texto legible.

## Entrada que respeta la intención

Contrato normativo de producto propuesto en [01 · Gestos y estados](01-requisitos-porta.md). Adaptación Android mediante [MotionEvent](https://developer.android.com/reference/android/view/MotionEvent) y [InputConnection](https://developer.android.com/reference/android/view/inputmethod/InputConnection).

- Capturar cada contacto con ID estable, herramienta, hora de evento, coordenadas, botones, historial y cancelación, incluidas las de palma. El índice puede cambiar al retirar un dedo. Enviar lotes a Rust y resolver allí los plazos con el reloj del evento. Reservar la zona real del vídeo antes de abrir el teclado. Navegación de Android y controles superpuestos tienen sus propias zonas. Evitar que un reconocedor de Compose consuma el segundo contacto.
- En modo panel táctil, 1:1 visual, inercia interrumpible y cursor local separado. El usuario puede hacer un toque y mantener el siguiente para arrastrar sin clic previo y cambiar de dedo repetidas veces. En directo, invertir traslación por IME, márgenes, recorte, rotación y escala. Rechazar contactos en bandas externas. El clic incluye posición, época de pantalla y secuencia. Si el cursor ya viene incrustado, ocultar el cursor local antes de dibujar dos.
- El S Pen puede ofrecer posición absoluta, hover, punta izquierda y botón lateral derecho cuando la herramienta y el evento lo permitan. Cancelar la palma sin destruir un arrastre válido de otra herramienta. Mantener presión, inclinación y borrador como capacidades independientes, sin prometer que el escritorio las consuma. Ratón físico con rueda de dos ejes y teclado físico por códigos de tecla, pulsación, repetición y liberación. Precedente Game.java:2259–2334 y Game.java:2497–2587.
- El IME mantiene local la composición. Confirmar una sola vez al terminar, sin duplicar al recibir `commitText` seguido de `finishComposingText`. Procesar sustitución y borrado por puntos de código sin romper pares sustitutos, distinguir atajos y evitar inventar texto alrededor del cursor remoto. Probar «mañana», «¿qué tal?», diéresis, emoji, texto combinado, dictado, pegar y retroceso en terminal y navegador. No conservar el contenido en registros. Precedente StreamView.java:73–154. El destino Linux puede carecer de inserción Unicode universal, como explica [02-stack-linux.md](02-stack-linux.md).
- Mantener botón flotante reubicable, barra de modificadores y acceso al panel de teclas especiales. Desplazar localmente la vista para descubrir la zona de edición, sin cambiar resolución de Linux al abrir el teclado. Al perder foco, soltar solo botones y modificadores generados por la sesión. Referencia KeyboardOverlay.java:564–632.

## Sonido y retorno de sensores

**Propuesta.** Partir de AAudio por NDK para mantener la ruta propia en Rust. Comparar [Oboe de baja latencia](https://developer.android.com/games/sdk/oboe/low-latency-audio) si facilita compatibilidad y recuperación y se admiten dependencias nativas C++. Usar la frecuencia nativa del dispositivo, convertir fuera del callback si difiere de 48 kHz y evitar asignación, E/S, JNI o espera de red en el hilo de audio. Medir underruns y cambios altavoz, auriculares y Bluetooth. Jitter de red y búfer del dispositivo se miden por separado.

El móvil debe poder prestar su cámara y micrófono al PC. Tras [permisos de grabación](https://developer.android.com/guide/topics/media/mediarecorder) y [cámara](https://developer.android.com/guide/topics/media/camera), comprobar consentimiento por equipo, selección local, primer plano y demanda remota. Un rechazo deja operativa la sesión. Micro mono Opus, reloj propio, control de mute fiable y colas purgadas al silenciar. Evitar doble cancelación de eco. Cámara con Camera2 a superficie del codificador, o CameraX si simplifica la capa Kotlin. Probar H.264 720p30 como techo inicial, orientación correcta, sin reflejar la imagen transmitida salvo elección. Recortar antes la cámara que el control. Basado en phone_camera.md:122–139 y phone_microphone.md:18–42. Sin capturas en esta fase.

## Ciclo de vida y red

| Transición | Comportamiento propuesto |
|---|---|
| Inicio desde pantalla visible | Confirmar permisos necesarios. Mantener identidad y sesión fuera de la Activity. Aplicar solo un tipo de servicio en primer plano que corresponda al uso y cumpla prerrequisitos. Validar en el API objetivo el acceso a red local, arranque de servicios, notificaciones y permisos mientras se usa la app. |
| Home, Recientes, pantalla apagada | Conservar sesión lógica y señal mínima si el sistema lo permite. Aviso visible para terminar. Apagar sensores, silenciar, suspender vídeo en origen y liberar el decodificador si desaparece la superficie. No depender de un bloqueo de energía indefinido. |
| Regreso o proceso recreado | Restablecer superficie y decodificador, pedir cuadro completo y estados de cursor y geometría. Si se perdió el proceso, reautenticar, restaurar solo la sesión autorizada y exigir que se cumplan de nuevo las condiciones de sensor. No reinyectar texto ni teclas. |
| Wi‑Fi ↔ móvil, VPN o IP nueva | Escuchar cambios con ConnectivityManager. Distinguir red subyacente, red predeterminada, validación y política de VPN. No forzar bypass. Probar nueva ruta, migrar si es viable y si falla abrir nueva conexión autenticada. No esperar descubrimiento LAN en datos móviles. Conservar la misma salida virtual durante una gracia limitada. |
| Atrás, desconectar, retirar la tarea o revocación | Terminar según intención, liberar entradas, audio, cámara, servicio y recursos de energía. Una acción de cierre gana a cualquier reconexión pendiente. No activar nuevos sensores por una respuesta tardía. |

Fuentes para las restricciones, [ciclo de vida](https://developer.android.com/guide/components/activities/activity-lifecycle), [servicios en primer plano](https://developer.android.com/develop/background-work/services/fgs/service-types), [estado de red](https://developer.android.com/develop/connectivity/network-ops/reading-network-state) y README.md:115–123. La permanencia indefinida en segundo plano no está demostrada. Validar con ahorro de energía de Samsung y cambio real de red en una fase autorizada, verificando vídeo nuevo, sonido recibido y una acción confirmada por el PC.
