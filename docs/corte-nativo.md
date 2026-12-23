# Corte 2 · DP-3 nativo y control desde el Galaxy Book

> Registro histórico del corte 2. Desde el corte 5, los portátiles usan una [pantalla virtual](corte-pantalla.md) sin portal y sin bandas. Para conectar sigue la [guía vigente](uso-diario.md).

**Para salir del visor pulsa Ctrl+Alt+Q** (posición física de la Q).
Escape actúa en la torre. También se puede escribir `cerrar` en la terminal
de la torre. Ambas salidas conservan el vínculo y el permiso recordado.

## Conexión

Usa el mismo ejecutable en ambos equipos. El protocolo de vídeo y entrada
es la versión 2. Puedes conservar el emparejamiento del primer corte. Para
compilar, dar de alta o revocar, consulta la [guía de Linux](corte-1.md).

En la torre, solo cuando quieras compartir el escritorio, ejecuta
`./vano permitir 192.168.4.27:48372`. En el portátil, ejecuta
`./vano conectar 192.168.4.27:48372`. Sustituye la dirección en ambos si
cambia la IP de la torre. Una vez reconocidos los dos equipos, el visor
prepara la ventana y la torre pide a KDE teclado, puntero e imagen.

Si aparece «Control remoto» en HDMI-A-5, acepta en la torre. KDE 6.6
comparte aquí el espacio de trabajo completo. Vano recorta 2560 × 1440
a partir de (2560, 0) y comprueba la región de entrada. **Mantén la
disposición de monitores del primer corte.** La geometría no distingue
dos monitores iguales que se hayan intercambiado.

El permiso anterior puede cubrir solo el puntero. Si KDE devuelve esa
autorización parcial, Vano la descarta antes de abrir la captura y pide
repetir la conexión. Al conceder los dos dispositivos se pide persistencia
de modo 2 y se guarda la siguiente llave que entregue KDE. `revocar` en la
torre retira un vínculo y conserva la llave. Para borrarla usa `olvidar-portal`.
La [guía de uso diario](uso-diario.md) explica cómo dejar la torre disponible.

## Vídeo

| Opción de la torre | Valor inicial | Cuándo cambiarlo |
|---|---|---|
| `--mbps N` | 100 | De 10 a 150 Mbps. Es el objetivo de NVENC con tasa variable. El consumo depende de la imagen y del movimiento. |
| `--fps N` | 120 | Con `30` o `60` se reduce la carga. El visor limita el máximo según el refresco que le comunica Wayland. PipeWire puede conceder 60. |
| `--h264` | HEVC 4:4:4 | Selecciona H.264 4:2:0 a la misma resolución para receptores que no admiten HEVC 4:4:4. |

Las opciones van después de la dirección de `permitir` o `patron`, o tras
`muestra`. El visor anuncia los perfiles de decodificación de VA-API.
La torre prefiere HEVC 4:4:4, después HEVC 4:2:0 y luego H.264.
Si falla VA-API o la importación de superficies, prueba primero
`--h264` en la torre. Para decodificar
por software añade `--cpu` a `conectar`, `comprobar` o `verificar` en el
visor. En ventana se elige el dispositivo Vulkan del mismo nodo DRM que
VA-API. Con CPU, `abrir` y `conectar` piden HEVC 4:2:0 o H.264 a 30 fps y siguen
usando Vulkan para presentar. Si falla la decodificación o la importación,
`vano abrir` reanuda una vez por CPU con la misma torre. La captura del
portátil baja el ritmo si se acumula espera de envío.

Si Wayland aún no ha asignado la ventana a un monitor al negociar, se toma
el primer refresco disponible. Con varias pantallas de distinta frecuencia
puede no corresponder al panel elegido. Si no se conoce ninguno, se pide
hasta 120 fps. Mover el visor después no cambia el límite acordado.

El visor usa pantalla completa. En 2880 × 1800, incluso a escala 1,4,
cada píxel de vídeo ocupa uno del búfer. Quedan bandas negras de 160 px
a izquierda y derecha y 180 px arriba y abajo. Ampliar 1,125 veces para
llenar el ancho exigiría interpolar los trazos finos. Si el vídeo no cabe,
se reduce conservando la proporción. Con esta vista 1:1 la letra de la torre
se ve más pequeña que la de la interfaz del Galaxy Book a escala 1,4. El
corte 5 prevé una salida virtual de KDE para ajustar el tamaño al cliente.

Cuando se detiene la captura porque el escritorio está quieto, Vano deja
pasar algo más de dos periodos desde el último envío y vuelve a codificar
su propia copia a la frecuencia negociada. Así mejora el texto que acaba
de aparecer. Una captura nueva tiene prioridad y reinicia el plazo.
Al cumplirse un segundo desde la última captura se dejan de generar
cuadros. El visor conserva la imagen y la conexión sigue activa.
Cada imagen que entregue el compositor renueva el plazo, aunque
parezca idéntica a la anterior.

## Teclado y ratón

- Se envían códigos físicos evdev. La distribución de la torre decide qué
  carácter aparece. Se admiten modificadores y combinaciones. El envío de
  texto Unicode por separado queda para el cliente móvil.
- Con foco e imagen visible el visor pide a Wayland inhibir atajos locales
  para que Meta y Alt+Tab lleguen a la torre. El compositor puede reservar
  combinaciones o recuperar el control. El visor avisa en la terminal si
  falta el protocolo o se desactiva la inhibición.
- Al salir con Ctrl+Alt+Q, Ctrl y Alt ya han llegado a la torre y se
  liberan al cerrar. La Q no llega.
- Funcionan los botones izquierdo, central y derecho, la rueda en ambos
  ejes y el desplazamiento continuo del panel táctil. El protocolo admite
  unidades de 1/120 de paso. En la versión actual de winit para Wayland
  la rueda física puede llegar solo en pasos enteros. El panel conserva
  fracciones de píxel.
- Las bandas no inician clics ni desplazamientos. Al cruzarlas durante
  un arrastre, la posición se limita al borde hasta soltar el botón.
- Perder el foco libera las pulsaciones. Mientras las hay, el visor las
  renueva cada 100 ms. Si pasan 500 ms sin renovación, la torre termina
  la sesión y libera la entrada. Tras un corte de red puede ser necesario
  volver a conectar. Hay un máximo de 64 pulsaciones simultáneas.

## Pruebas sin compartir el escritorio

1. Sigue el [alta en estados temporales separados](corte-1.md#ensayos-sin-escritorio).
   Para probar la LAN usa en ambos equipos la IP privada de la torre y un
   puerto de laboratorio, por ejemplo `192.168.4.27:48378`.
2. Ejecuta `./vano patron 192.168.4.27:48378` en la torre y
   `./vano comprobar 192.168.4.27:48378 30` en el portátil. El visor valida
   un movimiento, un clic y el cambio de una franja cuadro a cuadro.
   Repite con `--fps 60` y después con `--h264 --fps 60` en la torre.
3. Para comprobar la conversión de las 120 superficies a Vulkan y sus
   huellas de luminancia, transporta la salida de `./vano muestra` a
   `./vano verificar`. Repite con `./vano muestra --h264`.
4. La [suite de Rust](corte-1.md#compilar-en-la-torre) incluye un servidor
   EIS aislado. Comprueba acordes, botones, rueda, cambios de dispositivo,
   desconexión, expiración, permisos y límites de la captura. No necesita
   abrir el escritorio del usuario.

## Mediciones del laboratorio

El patrón de nitidez tiene texto DejaVu Sans Mono de 9 a 13 px en cinco
colores, repetido cada 16 px. Se midió el PSNR RGB frente al original
en una región de 2048 × 1120 desde (256, 160). Se decodificó con FFmpeg
y se llevó solo la imagen de 720p a 1440p con Lanczos. Como referencia,
el primer cuadro del corte 1 en H.264 a 10 Mbps dio 14,48 dB.

En esta prueba PipeWire entregó una sola imagen y quedó en reposo.
El Galaxy Book recibió el vídeo por Wi-Fi a 1440p, con el objetivo de
100 Mbps. Los tiempos se cuentan desde el primer cuadro decodificado.

| Perfil | Primer cuadro | A los 0,5 s | Al segundo | A los 2 s |
|---|---:|---:|---:|---:|
| HEVC 4:4:4 a 120 fps sin refinamiento | 25,85 dB | 25,85 dB | 25,85 dB | 25,85 dB |
| HEVC 4:4:4 a 120 fps | 25,85 dB | 39,15 dB | 42,15 dB | 42,15 dB |
| HEVC 4:4:4 a 60 fps | 24,35 dB | 39,13 dB | 43,51 dB | 43,51 dB |
| H.264 4:2:0 a 60 fps | 25,06 dB | 25,89 dB | 25,93 dB | 25,93 dB |

El texto superó los 40 dB en 0,55 s con HEVC a 120 fps y en 0,57 s
a 60 fps. En el primer segundo, incluida la imagen inicial, los tres
perfiles actuales usaron 41,95, 44,36 y 71,89 Mbps de vídeo respectivamente.
En el segundo siguiente los tres usaron 0 Mbps de vídeo. Queda el tráfico
de control de la sesión. En este texto a color, el refinamiento en H.264
cuesta 60,78 Mbps durante el primer segundo y mejora menos de 1 dB.
Conviene reservarlo para equipos sin HEVC 4:4:4.

En la prueba inicial con vídeo continuo en KWin virtual, la imagen del
visor antes de componer dio 42,34 dB en ese recorte, con las cuatro
bandas negras en sus coordenadas exactas.
La ruta acelerada importa la superficie Intel de cuatro componentes por
DRM PRIME y ordena los canales en Vulkan, sin bajar el cuadro a la CPU.

En la RTX 4090 se eligió NVENC P4 con ajuste de latencia ultrabaja, sin
cuadros B ni anticipación. En texto a 60 fps, la mediana de codificación
fue de unos 4 ms. P5 costó unos 4,9 ms con una diferencia inferior a
0,01 dB en la comparación de presets. Se reservan 160 ms de capacidad
del búfer de tasa para el detalle inicial. Cada sesión empieza con un
cuadro clave. Los flujos fiables conservan todas las referencias en orden.
En `/4`, si los datagramas no bastan, el visor [pide una nueva IDR](uso-diario.md#fuera-de-casa).
Se usa el intervalo máximo entre claves. Así se evita la pausa de renovar toda
la imagen cada diez segundos. Con texto denso y una franja alterna a
60 fps, el mayor cuadro en torno al antiguo límite de 600 cuadros pasó de
1 379 634 a 121 bytes. La imagen inicial sigue siendo grande. Una clave
de texto de 1 380 950 bytes superaba el límite anterior de 1 MiB.
Ahora caben dos flujos de 4 MiB y quedan 64 KiB de margen para el control.

En la primera comparación por Wi-Fi se alternaron cuatro sesiones de
32 s de patrón simple con límite de 120 fps. En las ventanas completas
de cinco segundos, el visor promedió 115,56 y 117,51 fps con la versión
anterior y 114,09 y 114,20 con esta. Las pruebas cortas incluyen pausas
variables del enlace. En cinco minutos se verificaron 34 499 alternancias
con esta versión, con una mediana de 116,04 fps por ventana. Durante un
escaneo del Galaxy Book el intervalo máximo entre cuadros en el visor
llegó a 123,6 ms y el ping a 124,6 ms. En loopback el máximo del visor
fue 20,6 ms en 64 s. No se sostuvieron 120 fps constantes por Wi-Fi.

Con texto denso en HEVC se verificaron 3571 alternancias en 32 s a 120
y 1924 a 60. El peor intervalo del visor pasó de 178 a 36 ms a 120 y
de 168 a 38 ms a 60. Estas pruebas de LAN se hicieron sin ventana y
no miden la presentación ni la latencia hasta el panel físico.

## Prueba en vivo pendiente

Con permiso del usuario, abre un documento vacío en DP-3. Tras conectar,
comprueba las esquinas, el arrastre hacia una banda, tres botones y rueda.
Escribe una línea de texto fino y déjala quieta dos segundos para comprobar
la nitidez. Selecciónala con Mayús y las flechas y prueba Meta y Alt+Tab.
Comprueba que se activan en la torre. Sal con
**Ctrl+Alt+Q** y vuelve a conectar para verificar que el permiso
queda recordado. Termina con `cerrar` para conservar el alta.
