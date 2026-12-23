# Corte 3 · Controlar la torre desde Android en la LAN

> Este documento conserva el procedimiento del corte 3. Para la versión actual del teléfono, consulta [Pantalla del cliente](corte-pantalla.md).

La torre comparte el DP-3 existente de 2560 × 1440, en (2560, 0).
Los monitores siguen encendidos. El teléfono conserva la proporción del
escritorio al girar. Las bandas también sirven de panel táctil. El ajuste
del escritorio al tamaño del teléfono queda para el corte 5.

## Compilar e instalar

En la torre prepara las [dependencias de Linux](corte-1.md#compilar-en-la-torre),
libei 1.4 o posterior, `libxkbcommon-dev` y `libopus-dev` (también para el portátil).
Para Android se necesitan Rust estable, CMake, JDK 17, SDK 37, build-tools 37.0.0 y NDK
29.0.14206865. El teléfono necesita Android 15 o posterior. Desde la raíz
del repositorio ejecuta lo siguiente.

```sh
export ANDROID_HOME="$HOME/Android/Sdk"
export PATH="$HOME/.cargo/bin:$PATH"
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
cargo build --release --locked --bin vano
(cd android && ./gradlew :app:assembleDebug)
adb -s "$SERIAL" install -r android/app/build/outputs/apk/debug/app-debug.apk
```

Selecciona en SERIAL el dispositivo de prueba ya autorizado. El APK contiene
las dos arquitecturas, usa la firma local de depuración y se instala como
`app.vano`. No necesita ADB para funcionar. La identidad y el vínculo se
guardan en el espacio privado de la aplicación, fuera de la copia de seguridad.

En el S26, si está bloqueado, desbloquéalo con `adb-telefono --unlock` antes de
`adb install`; si falla, no lo repitas. Vuelve a bloquearlo con `--lock` al
terminar. Play Protect puede
preguntar en pantalla si envía la app a Google para un control de seguridad, y
la instalación espera esa respuesta: si parece colgada, mira la pantalla antes
de cortarla o repetirla. Elige «No enviar», porque sería un envío a un tercero.
Después compara `sha256sum android/app/build/outputs/apk/debug/app-debug.apk`
con `adb -s "$SERIAL" shell 'p=$(pm path app.vano); sha256sum "${p#package:}"'`.

Para compilar a mano con `cargo ndk`, indica la API de Android con `-P` o `--platform`, como `-P 35` en `android/app/build.gradle.kts`: `-p` es el paquete de cargo. Con CMake 4, `audiopus_sys` necesita además `CMAKE_POLICY_VERSION_MINIMUM=3.5`.

## Alta del teléfono

1. Conecta el teléfono y el computador a la misma red de confianza. En Vano
   del computador abre **Este equipo** o **Vincular equipo** y pulsa
   **Dejar entrar al teléfono**. Si hay una sesión en curso, espera a que
   termine o pulsa **Cortar**. Puedes dejar el servicio como está.
2. En Vano del teléfono toca **Vincular equipo** si ya tienes fichas.
   Escribe el nombre y la IPv4 que aparecen en el computador, por ejemplo
   **Torre** y `192.168.4.27`. Pulsa **Continuar** y concede acceso a la red
   local si Android lo solicita.
3. Compara los **ocho dígitos** en ambas pantallas antes de dos minutos.
   Si difieren o no reconoces la solicitud, pulsa **No coincide** y cancela
   en el teléfono. Si coinciden, pulsa **El código coincide** en ambos.
4. Espera **Teléfono vinculado** en el computador y **Equipos** en el teléfono.
   Si el acceso está apagado, **Permitir el acceso** lo activa. **Listo**
   lo deja apagado y te lleva a **Este equipo → Pueden entrar**.
   Con el acceso activo, toca directamente la ficha en el teléfono.

Mientras vinculas, Vano reserva el escritorio y usa UDP 48372 solo para
el alta en la interfaz física de la red privada. El servicio recupera la
escucha habitual al terminar. La [alternativa por terminal](uso-diario.md#alternativa-por-terminal-para-huellas-y-teléfono)
requiere detener previamente las escuchas. Sigue allí los pasos para
comparar el código con la terminal y volver a iniciarlas.

El alta móvil tiene su propio ALPN. Ambas partes comprometen 32 bytes de
azar antes de revelarlos. Cada compromiso SHA-256 incluye el papel y el
exportador TLS ligado a las huellas de torre y visor en ese orden. Se
comprueban ambos compromisos antes de mostrar el código derivado de los
dos valores y del mismo canal. El código breve tiene una probabilidad
aproximada de coincidencia fortuita de uno en cien millones por intento.
Hay un intento por escucha, sin reintento automático. Las conexiones
posteriores exigen las huellas completas por TLS mutuo. El portátil
mantiene su alta original y su propio perfil de vídeo.

Si el alta se interrumpe y solo se guarda en un extremo, usa **⋮ → Olvidar
equipo** en el teléfono y **Este equipo → Pueden entrar → Quitar**
en el computador donde aún figure el teléfono antes de repetirla.
Estas operaciones son independientes.
Revocar en el teléfono no retira el acceso en la torre. Revocar el móvil
en la torre conserva el vínculo del portátil y la llave del portal.

## Conectar y probar

**Actualiza Vano en la torre antes de usar la escucha manual `permitir-movil`.** Si el ejecutable es antiguo, la consulta de estado que envía la lista de equipos puede cerrar la escucha con «perfil incompatible» antes de que toques la ficha.

1. Con el servicio activo, toca **Equipos → Torre** en el teléfono.
   Solo si el servicio está detenido y quieres una escucha manual,
   ejecuta `target/release/vano permitir-movil 192.168.4.27:48372` en la
   torre con su dirección y toca la ficha dentro de un minuto. Se requiere
   el permiso de KDE guardado para teclado y puntero. Si falta, Vano se
   detiene antes de abrir el portal. Si KDE invalidó la llave, todavía
   puede mostrar el diálogo en HDMI-A-5. No se altera la configuración
   del portal ni se elude la confirmación.
2. Mueve el puntero por diferencias. Un toque espera la ventana del doble
   toque. Dos toques producen ambos clics al soltar el segundo. Mantén
   un dedo quieto 600 ms para el derecho. Para arrastrar, toca y vuelve
   a apoyar el dedo. Mueve o mantén el segundo contacto 250 ms. En el borde
   apoya otro dedo antes de levantar el anterior, tres veces. Solo al
   levantar el último se debe soltar la carpeta.
   Fuera de un arrastre, desliza dos dedos en vertical. El contenido sigue a los dedos y el puntero queda quieto.
3. Pulsa Inicio, vuelve y gira en ambos sentidos. Comprueba que aparece
   otra imagen y no se repite el clic. La conexión sigue abierta mientras
   Android mantiene el proceso. El vídeo se suspende sin superficie y
   vuelve con una imagen independiente. Perder el foco cancela los gestos.
4. Oculta el teclado. En pantalla completa, el primer gesto desde el
   borde puede mostrar solo las barras de Android. Cuando pulses **Atrás**,
   verás un aviso y seguirás conectado. Para desconectar, pulsa **Atrás** otra vez
   antes de dos segundos. En la torre escribe `cerrar` para terminar o
   `revocar` para retirar el alta móvil. Cada sesión requiere una escucha nueva.

El perfil móvil usa HEVC Main 4:2:0, 45 Mb/s VBR, sin cuadros B, hasta
60 fps. La entrega es directa a SurfaceView. Se prefiere MediaCodec
acelerado con baja latencia cuando lo anuncia. La torre usa el mismo
portal del [corte nativo](corte-nativo.md).

## Habilitar texto Unicode en KDE

Este permiso es opcional. Requiere la versión 6 de `org_kde_kwin_fake_input` en KWin.
Plasma concede a **ese ejecutable** permiso de entrada adicional, independiente
del portal. Usa solo un binario de confianza en una ruta estable que nadie
más pueda modificar. En la sesión de Plasma de la torre ejecuta una vez el
siguiente bloque desde el repositorio. El ejemplo presupone una ruta absoluta
sin espacios ni caracteres especiales.

```sh
(
  set -eC
  bin=$(realpath -e target/release/vano)
  apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
  mkdir -p "$apps"
  sed "s|@VANO@|$bin|" linux/vano.desktop.in > "$apps/vano.desktop"
  kbuildsycoca6
)
```

Si el archivo ya existe, el bloque se detiene sin sobrescribirlo. Para
retirar la autorización, cierra Vano y elimina solo el archivo creado por
ese bloque. Después ejecuta `kbuildsycoca6` de nuevo. Si cambia la ruta del
binario, vuelve a crear la declaración. La app y la torre siguen funcionando
con ASCII sin ese permiso. La consola indica `Texto Unicode de KWin: true`
cuando el compositor ofrece la interfaz. Si no está disponible, el teléfono
avisa al intentar enviar una palabra que la necesite.

## Escribir

Arrastra el botón de teclado hasta el borde que prefieras. Vano conserva
el lado y la altura relativa. Tócalo para escribir. En vertical, el icono
de cuatro flechas despliega Esc, Tab, Alt y las flechas de dirección.
En horizontal caben en la misma fila. Win, Mayús, Ctrl y Alt quedan pulsadas
hasta volver a tocarlas, ocultar el teclado o perder el foco. Bloq Mayús
actúa sobre la torre. El botón de la derecha oculta el teclado.

El vídeo conserva su tamaño. Vano desplaza la vista en el teléfono para
mostrar la zona del puntero. Sitúalo donde vayas a escribir, porque el
portal no comunica la posición del cursor de texto.

El IME compone en el teléfono y confirma una vez. Las teclas físicas
corresponden al mapa `us` y viajan por EIS. Solo los caracteres que faltan
en ese mapa se envían con `keyboard_keysym`. Vano comprueba el permiso del
portal antes de enviarlos y sincroniza los dos canales para mantener el
orden. No cambia la distribución del usuario ni usa el portapapeles.
Prueba «mañana ¿qué tal? pingüino 😀», añade otro emoji y bórralo.
Se cuentan puntos de código con las longitudes UTF-16 de los últimos 256
caracteres enviados. El editor remoto decide cómo trata un grafema compuesto.
Vano no puede consultar el texto que ya había en el campo.

Un teclado físico conectado al teléfono por Bluetooth, USB o DeX también
escribe en la torre. A diferencia del IME, cada tecla viaja por su posición,
con sus pulsaciones y liberaciones, y la torre la interpreta con su propia
distribución. La repetición la genera la torre. Las teclas de sistema de
Android (Atrás, Inicio de Android, Menú, Buscar, volumen, brillo y
multimedia) siguen en el teléfono, y Android puede reservarse algunos atajos.
Al cambiar de aplicación o perder el foco, Vano suelta todas las teclas
pulsadas. Las teclas que envía `adb shell input text` llegan como texto,
igual que el IME.

## Sonido de la torre

Al ver el escritorio en Android, PipeWire añade una salida estéreo **Vano**.
Cuando su monitor está listo, Vano cambia la salida efectiva de WirePlumber
(`default.audio.sink`). Las aplicaciones que siguen la salida predeterminada
deben oírse solo en el teléfono. Una aplicación con un destino fijo puede
requerir que la muevas a **Vano** en el mezclador de Plasma.

Vano conserva la preferencia guardada, el historial, el volumen y las
entradas. Si cambias la preferencia de salida en Plasma durante la sesión,
Vano respeta esa elección. Al elegir de nuevo el altavoz que ya estaba
guardado, PipeWire puede omitir el aviso de cambio. Para volver a ese
altavoz puedes desconectar o elegir primero otra salida y luego el altavoz.
Al conectar o retirar dispositivos, WirePlumber puede cambiar la salida
un instante mientras vuelve a calcular el destino.

Al cambiar de aplicación en Android se suspende la escucha y se conserva
la salida hasta desconectar. Al salir, incluso si muere el
proceso de la torre, la salida temporal desaparece y WirePlumber vuelve
a aplicar la preferencia del usuario.

El monitor apunta al número de serie de esa salida y no puede recurrir
a otra fuente. Opus de baja latencia usa 48 kHz, dos canales, 128 kb/s
y bloques de 10 ms. Viaja por datagramas en la misma conexión QUIC.
Cada bloque indica generación de superficie, secuencia y tiempo en el
emisor. El teléfono descarta generaciones pasadas y repeticiones. Empieza
con 30 ms de reserva y adapta el objetivo entre 20 y 80 ms. Vano prepara
la salida de baja latencia de AAudio mientras Android crea la superficie
y la arranca al reunir los tres primeros bloques. Si la cola se desborda
al abrir la salida, continúa desde el audio disponible y cuenta el salto.
Si se alarga la ruta y la cola de red se vacía, Opus cubre el hueco sin
descartar en cadena los bloques que todavía están en camino.

La cola del dispositivo arranca con dos ciclos de AAudio y un mínimo de
20 ms. Tras consumir dos ciclos sin vaciados, Vano solicita un ciclo más
10 ms, con un mínimo de 15 ms. Si hay un vaciado intenta recuperar el
tamaño inicial hasta que se reabra la salida. Cada línea de registro
`AAudio burst` muestra el ciclo y el tamaño concedido en cuadros. Los
contadores de cuadros escritos y consumidos ajustan el ritmo de entrega.
Si cambia la salida, Vano intenta reabrirla. Un fallo persistente al abrir
AAudio o un error del monitor de PipeWire termina la sesión y libera la
salida temporal para no dejar la torre enviando sonido a un destino mudo.
La sesión también termina si se pierde el altavoz o la metadata de
WirePlumber, o si PipeWire no confirma la selección en dos segundos.

## Verificación sin escritorio real

`cargo test --workspace --locked` incluye las trazas táctiles y el alta
con dos instalaciones temporales. Ejecuta también
`cargo test --locked -p media --lib nvenc_vaapi_y_cpu -- --ignored`
en la torre con las dos GPU. Para el ensayo completo usa exclusivamente
un portal simulado, EIS, KWin virtual y PipeWire privados, estado de
laboratorio y puerto 48378. Tras verificar dos segundos de vídeo con
la sonda de docs/decisiones.md, la torre escucha en `127.0.0.1:48378` y el AVD
entra por `10.0.2.2:48378`. En el AVD, `adb -s "$SERIAL" logcat -s Vano`
muestra tiempos locales de entrada a salida de MediaCodec y RTT de QUIC.
El recuento corresponde a cuadros decodificados, sin medir el panel físico.

Si aíslas el AVD con `unshare -Urnm`, entra a sus espacios de nombres con
`nsenter --preserve-credentials --wdns=<dir> --user --mount --net --target <pid>`,
con `<dir>` visto desde dentro del espacio de montajes. Sin
`--preserve-credentials`, `setgroups` falla. Con `--wd`, el directorio de
trabajo queda fuera del espacio de montajes y un `rename` hacia él puede dar
«Invalid cross-device link». Sin salida a Internet, Android 17 deja la red sin
conectar (`Active default network: none`). Solo en el AVD desechable, conéctala
con `adb -s "$SERIAL" shell settings put global captive_portal_mode 0` y
`adb -s "$SERIAL" shell cmd wifi connect-network AndroidWifi open` para usar
`10.0.2.2`.

Para capturar lo que envía el AVD, arranca el emulador con `-netsim-args "--pcap"`:
su Wi‑Fi pasa por netsim, y con el emulador 37.3.10 `-tcpdump` dejó un pcap vacío
con la app en `wlan0`. La captura queda en `/tmp/android-$USER/netsimd/pcaps/*WIFI.pcap`;
si `bwrap` monta `/tmp` como `tmpfs`, cópiala fuera antes de cerrar el emulador.
Filtra con `tcpdump -r <pcap> 'wlan dir tods'` para contar solo las salidas del
AVD; sin ese filtro, el punto de acceso repite cada difusión.

En el `XDG_STATE_HOME` privado, prepara `wireplumber/default-nodes` con
una salida configurada y otra en el historial. Crea ambos altavoces nulos
y reproduce un tono de 440 Hz sin fijar el destino. Verifica ambos canales
en **Vano**, silencio en la salida anterior y la vuelta del tono al cerrar
y al matar el proceso con SIGKILL. Compara el archivo antes y después.
Repite cambiando la salida durante la sesión y comprueba que se conserva.
Con el servidor Pulse privado, ejecuta `pactl set-default-sink Altavoz`
antes y durante la sesión. Si se mantiene **Vano**, elige la otra salida
y vuelve a elegir **Altavoz**. Verifica el destino con `pactl get-default-sink` y
los enlaces con `pw-link -l`.

En el AVD con navegación por gestos, muestra las barras del sistema si
están ocultas. Desliza desde el borde para volver, espera más de dos
segundos y repite. Ambos gestos deben mostrar el aviso y mantener la sesión.
Repite enseguida para desconectar. Comprueba que un solo gesto basta para
salir de la lista de equipos.

Para simular teclas físicas en el AVD depurable de laboratorio, `adb emu event send`
no genera transiciones. Usa `adb -s "$SERIAL" root` y `adb -s "$SERIAL" wait-for-device`.
Identifica el teclado con `adb -s "$SERIAL" shell getevent -pl`. Envía cada
transición en números con `sendevent` a ese dispositivo, seguida de `0 0 0`:
por ejemplo `sendevent /dev/input/eventN 1 30 1` y `sendevent /dev/input/eventN 0 0 0`
pulsan A. Termina con `adb -s "$SERIAL" unroot`. Nunca en el S26.

Solo para el AVD x86_64 de laboratorio, compila con
`./gradlew :app:assembleDebug -PvanoTone`.
La sonda calcula frecuencia, nivel RMS y correlación estéreo después de
decodificar y antes de ajustar el reloj. No conserva las muestras. Vuelve
a compilar sin esa propiedad para la entrega.

Cada cinco segundos de tráfico, la torre indica cuántos bloques aceptó
QUIC (`sent`), cuántos omitió por falta de acuses (`no_ack`) y cuántos
faltaron entre índices antes del envío (`upstream`). `ack_us` es la mayor
edad del último acuse al decidir un envío. `quic_tx` y `lost` son los
datagramas de audio transmitidos y los paquetes QUIC declarados perdidos
en toda la conexión, medidos justo antes del último envío.

En Android, la línea `rx` muestra los índices inicial y actual (`first`,
`index`), los datagramas recibidos por QUIC (`quic_rx`) y los leídos por
Vano (`received`). `inactive` y `full` cuentan los descartes por superficie
inactiva y por canal lleno. Los contadores se acumulan por conexión.
`gap_us` mide el mayor intervalo de la ventana entre bloques a la entrada
del envío en la torre o a la salida de QUIC en el teléfono.

El registro de Android da el objetivo de red en `jitter_ms`. Los contadores
`plc`, `skipped` y `underruns` acumulan respectivamente bloques reconstruidos,
saltos y faltas de datos en el dispositivo por cada apertura. `evicted`
cuenta los bloques expulsados por desbordamiento de la cola de red.
Un mismo bloque puede contribuir a `evicted` y a `skipped`. `local_us`
estima la media hasta presentar la primera muestra de cada bloque recibido.
Suma el tiempo desde el primer fragmento en el emisor, el tiempo de recepción
a escritura y la cola estimada por AAudio. `timestamp` cuenta cuántos bloques
tuvieron marca de presentación. Sin marca se usan los contadores de cuadros.
Faltan el trayecto de red, la captura anterior al primer fragmento y el
retardo algorítmico de Opus que imprime la torre. No mide latencia acústica.
