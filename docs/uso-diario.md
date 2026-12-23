# Vano para uso diario

## Instalar Vano en Linux

En Ubuntu 26.04 con Plasma 6 y Wayland, comprueba que el archivo procede de la entrega de Vano. Acompáñalo de este mensaje para quien lo recibe.

> 1. Haz doble clic en **Vano.deb**.
> 2. Arriba a la derecha, pulsa **Instalar de …/Vano.deb**.
> 3. Linux dirá «Autor desconocido» y «software no confiable». Es normal porque Vano no viene de la tienda de Ubuntu. Escribe la contraseña de tu computador.
> 4. Pulsa **Lanzar**, o busca **Vano** en el menú.
>
> Tus equipos vinculados y tus ajustes se conservan.

Si ya usabas Vano en la torre, el Galaxy Book o el MSI, cierra la aplicación y termina las sesiones remotas antes de instalar. Vano adopta la copia anterior y abre **Equipos** sin repetir el asistente. Conserva la identidad, los vínculos, los accesos directos, los ajustes, el origen autorizado y tus elecciones de acceso y actualización.

### Primer inicio

1. Revisa el **Nombre de este equipo**. Los otros equipos lo verán al vincularse.
2. Elige **Ahora no** para usar Vano solo como visor o **Sí, permitir** para que puedan entrar los equipos que vincules. Al continuar, Vano comprueba la integración con KDE sin abrir un diálogo del portal.
3. Revisa **Actualizar Vano automáticamente** y pulsa **Empezar**. La opción empieza encendida. Para recibir versiones nuevas tendrás que autorizar un origen en Ajustes.

Si cierras antes de **Empezar**, al volver encontrarás el mismo paso y tus respuestas. El servicio y las actualizaciones seguirán apagados.

Si KDE no deja compartir el escritorio, pulsa **Reparar**. Vano vuelve a registrar la aplicación y comprueba los permisos de captura y entrada. Puedes reintentar o elegir **Seguir sin acceso**. Para resolverlo después, abre **Este equipo** e intenta activar **Permitir que otros entren**. Si aparece el aviso de KDE, pulsa **Reparar** en el aviso y vuelve a activar el acceso.

Si falla el arranque, pulsa **Ver detalles** para consultar el motivo y **Reintentar** cuando lo hayas resuelto. También puedes elegir **Empezar sin acceso** y usar Vano como visor.

### Conectarse

Para controlar la torre necesitas Plasma Wayland iniciado o el [acceso a SDDM](#entrar-después-de-un-reinicio) instalado. En el portátil abre **Vano** desde el menú. En el teléfono toca la ficha del equipo. Para salir usa **Ctrl+Alt+Q** en Linux o dos veces **Atrás** en Android.

## Elegir equipo en Linux

Busca **Vano** en el menú de aplicaciones de Plasma y elige el escritorio que quieres abrir, por ejemplo **Vano · Galaxy Book**, **Vano · MSI** o **Vano · Torre**. También puedes hacer clic derecho en **Vano** en el menú o en la barra de tareas y elegir el equipo.

El acceso **Vano** abre la aplicación. En **Equipos** puedes elegir el destino, [vincular otro equipo](#vincular-dos-computadores) y cambiar qué hacer al abrir Vano. Los accesos se actualizan al instalar, actualizar, vincular o revocar un destino.

En la terminal, consulta los destinos con `~/.local/bin/vano equipos`. Solo las líneas **conectar** crean accesos. **permitir** y **permitir-movil** indican quién puede entrar a tu escritorio. Para conectar, usa el nombre tal como aparece en la lista.

```sh
~/.local/bin/vano abrir "Galaxy Book"
~/.local/bin/vano abrir MSI
~/.local/bin/vano abrir Torre
```

## Encender la torre

Deja la torre conectada por cable. En el firmware de la placa de la torre (MSI MPG Z790I EDGE WIFI, BIOS 1.I0), deja ErP Ready en Disabled (Settings › Advanced › Power Management Setup) y Resume By PCI-E Device en Enabled (Settings › Advanced › Wake Up Event Setup). Con otra versión del BIOS, la ubicación de esos menús puede cambiar. Sin la segunda opción, el paquete mágico llega y la torre sigue apagada. Configura también la interfaz Ethernet de Linux para que despierte al recibir el paquete mágico. En la torre puedes comprobarlo con `ethtool enp5s0` buscando `Wake-on: g`. Actualiza Vano en ambos extremos y conecta cada visor una vez con la torre encendida. Durante la sesión autenticada, Vano guarda la MAC y la dirección de difusión de la interfaz de la torre junto a las rutas de ese vínculo. Si cambias de tarjeta o de dirección LAN, vuelve a conectar con la torre encendida. Las versiones anteriores pueden seguir conectando. Antes de probar con la torre apagada, comprueba ambas opciones del firmware y `Wake-on: g`.

Si la torre no responde, pulsa **Encender** en la notificación de Linux o junto a **Reintentar** en Android. La opción aparece si el visor ya conoce la MAC. También puedes ejecutar `~/.local/bin/vano encender` para Torre o `~/.local/bin/vano encender "Galaxy Book"` para otro equipo vinculado y preparado para Wake-on-LAN. Vano intenta conectar durante unos 90 segundos. Puedes cancelar en Android o con **Ctrl+C** en la terminal.

Vano envía cuatro tandas en tres segundos por las rutas disponibles. Usa UDP 48372 para la IP pública guardada y la última IP de la LAN. En la LAN también usa UDP 9 para la difusión de esa red y para 255.255.255.255. No hace falta reenviar UDP 9 ni usar «Wake PC» (UDP 40009). **Desde fuera de casa solo funciona mientras el eero recuerde la MAC de la torre en su tabla ARP.** Cuando la entrada caduca, el reenvío puede dejar de llegar a la torre apagada.

El paquete mágico contiene seis bytes FF y la MAC repetida 16 veces. Viaja sin cifrar y no autentica a quien lo envía. Cualquiera que conozca la MAC y pueda entregar ese paquete podría encender la torre. El acceso al escritorio sigue exigiendo el vínculo de Vano. Para iniciar sesión después del arranque, instala el [acceso a SDDM](#entrar-después-de-un-reinicio).

## Permitir que entren a tu escritorio

En una instalación nueva de portátil el acceso está **apagado**. Una vez [vinculado el visor](#añadir-o-retirar-un-equipo), abre **Este equipo** en el computador que compartirá el escritorio y activa **Permitir que otros entren**. También puedes hacerlo desde la terminal.

| Acción | Orden |
|---|---|
| Permitir conexiones ahora y al iniciar sesión | `systemctl --user enable --now vano.service` |
| Cortar el acceso y dejarlo apagado | `systemctl --user disable --now vano.service` |
| Consultar si está escuchando | `systemctl --user is-active vano.service` |

El servicio espera sin capturar. Cuando entra alguien, la notificación muestra su nombre y permite **Cortar**. KWin despierta los monitores, los mantiene encendidos y crea una [pantalla a la medida del visor](corte-pantalla.md). Al terminar, devuelve las ventanas a sus pantallas. Si se pierde el enlace, reserva el escritorio durante 20 segundos para reconectar.

Al mostrar la sesión, el visor Linux te avisa una vez de que quienes estén junto al equipo remoto pueden verla. Si se interrumpe la red, deja abierta la ventana de `vano abrir` o `vano encender`. El visor reintenta al despertar el portátil o al recuperar la red. Entre intentos espera de 350 ms a 15 s. Para cancelar, cierra la ventana o pulsa **Ctrl+Alt+Q**.

Pasados los 20 segundos, la torre libera el escritorio y los dispositivos. Si la reserva venció por un corte de red, el mismo portátil puede volver a abrir el escritorio de Plasma automáticamente durante los 10 minutos siguientes. Para impedirlo, pulsa **Cortar** en la notificación de la torre. Si otro equipo entra o cierras la sesión de Plasma, también se cancela la reapertura. Actualiza ambos equipos para usar esta función. La reserva de SDDM sigue igual.

Solo se admite una sesión por equipo. Mientras controlas otro escritorio, nadie puede entrar al tuyo. Si ya te están controlando, termina la sesión antes de abrir el visor. Puedes invertir el sentido sin reinstalar ni reiniciar el servicio.

## Entrar después de un reinicio

Con la torre encendida y conectada por cable, toca **Torre** en el teléfono o abre **Vano** en el portátil. Comprueba que ves la pantalla de inicio de Kubuntu y la cuenta correcta. Escribe la clave allí, con el teclado de Vano en el teléfono, y pulsa **Intro**. SDDM comprueba la clave como si estuvieras delante de la torre. El visor vuelve a conectar por sí solo cuando se abre Plasma. Si el arranque tarda más de 15 segundos, vuelve a conectar. Con Plasma bloqueado basta la conexión habitual.

Los monitores locales siguen encendidos. Cualquiera a su lado puede ver la pantalla y usar el teclado. La opción también funciona al cerrar la sesión. El equipo debe conectarse a la red antes de iniciar sesión, por ejemplo con cable. Si el Wi-Fi requiere iniciar sesión, no podrás entrar a distancia. Una contraseña de firmware o de cifrado del disco anterior al arranque necesita intervención local.

### Instalación opcional en la torre

1. [Instala el paquete](#instalar-vano-en-linux). Abre Vano en la torre y pulsa **Administrar** en **Este equipo**. En una ventana estrecha, abre la pestaña **Este equipo**.
2. Activa **Permitir que otros entren** y revisa la lista **Pueden entrar**. Si está vacía, vincula primero un equipo que pueda entrar. Esos equipos también podrán ver y usar la pantalla de inicio, incluso apagar o reiniciar la torre. Necesitarán tu contraseña para acceder al escritorio.
3. Enciende **Entrar también después de reiniciar**, lee el aviso y pulsa **Activar**. Escribe la contraseña de administrador en el diálogo de Linux. Comprueba que la opción indique **Activo**.

El acceso de inicio y el de Plasma tienen interruptores independientes. Si apagas solo **Permitir que otros entren**, los equipos autorizados aún podrán usar la pantalla de inicio. Para impedirlo, apaga también **Entrar también después de reiniciar**.

**Al actualizar.** El acceso de inicio solo usa la versión instalada con **Vano.deb**. Instala el paquete nuevo desde la cuenta que activó la opción. Si esa cuenta adopta la versión nueva, el paquete actualiza también la copia de inicio.

- Si la actualización automática deja tu copia más nueva que el paquete, se suspende el acceso de inicio. Vano te avisará. Instala el nuevo **Vano.deb** antes de reiniciar.
- Si el paquete ya coincide con tu copia y solo falta actualizar el acceso de inicio, pulsa **Actualizar** en **Este equipo** y autoriza el cambio en Linux. Actualizar conserva el estado de ambos interruptores.
- Si detienes el servicio sin deshabilitarlo, se activará al reiniciar. Si lo deshabilitas sin detenerlo, los equipos aún podrán entrar al cerrar sesión hasta que reinicies. **Reparar** lo activa ahora y para los próximos arranques. Lee el aviso y autoriza el cambio. Puedes apagar el interruptor aunque la copia esté suspendida o Vano no pueda comprobar la actividad.

Esta opción requiere Kubuntu con SDDM Wayland, KWin, PipeWire, el menú de Plasma y systemd con `OpenFile=` (253 o posterior). La cuenta debe tener su carpeta en `/home/USUARIO`, accesible al arrancar, y usar la ruta de estado predeterminada. Solo la cuenta que activó la opción puede cambiarla. El instalador no cierra Plasma ni cambia SDDM, PAM, el inicio automático o las reglas del router. Si restauras directorios completos desde una copia de seguridad, reinicia también la unidad con `sudo systemctl restart vano-inicio.service`. Para diagnosticar un fallo, consulta `journalctl -u vano-inicio.service`.

**Permisos.** Los permisos de entrada `permitir` y `permitir-movil` también autorizan a ver y manejar SDDM, incluidos los controles de apagado del tema. Revisa `~/.local/bin/vano equipos` antes de activar esta opción. Un vínculo `conectar` por sí solo no da acceso. El servicio de red usa el UID del dueño, con un espacio de nombres de usuarios privado y acceso de solo lectura a `~/.local/state/vano` y a todo `~/.local/bin`. Usa la misma identidad y vuelve a comprobar las autorizaciones. No se copian llaves. Se oculta el archivo del portal.

El proceso gráfico funciona como `sddm`, sin red IP y sin acceso a `/home`. KWin reconoce la copia de sistema por su entrada de aplicaciones y le concede las dos interfaces de captura y entrada. El proceso actualiza el índice de aplicaciones de KDE de `sddm` en su caché, con configuración temporal privada. Usa el socket Wayland del greeter activo de `seat0` y comprueba su sesión con logind. En esta torre el acceso a GPU se limita a `/dev/dri/renderD128`, `/dev/dri/renderD129`, `/dev/nvidia0`, `/dev/nvidiactl`, `/dev/nvidia-uvm` y `/dev/nvidia-modeset` para EGL, CUDA y NVENC. Antes de escuchar comprueba que puede abrir el nodo de render de NVIDIA y los cuatro dispositivos de NVIDIA. Si udev aún no ha terminado, deja un aviso y reintenta con una unidad nueva. No se abre `/dev/uinput` ni se controla KMS.

Ambos procesos ejecutan `/usr/local/lib/vano/vano-inicio`, propiedad de root, sin capacidades ni posibilidad de adquirir privilegios. Solo systemd abre el canal Unix privado. Vano no registra lo escrito. En SDDM no se activan sonido, cámara, micrófono ni portapapeles. Al desaparecer el greeter se cierra la captura y se libera UDP 48372. Queda en `/run/vano-inicio` una reserva de un uso para la huella del visor y su destino durante un máximo de 15 segundos. Si el visor cambia de red antes de iniciar sesión, solo puede retomar esa misma pantalla de inicio. Solo el fin de SDDM con el visor conectado permite el traspaso a Plasma. Vano espera a que esté disponible el aviso local con **Cortar**. El servicio de Plasma exige de nuevo su certificado y un vínculo vigente. Al cerrar la sesión vuelve la escucha de inicio.

### Revocar o retirar el acceso de inicio

Para revocar un equipo perdido, usa el sentido y el nombre exactos de `vano equipos`. Sustituye **S26 Ultra** por el nombre de la fila `permitir-movil` de ese teléfono. El ejemplo retira su permiso tanto en SDDM como en Plasma. La escucha de Plasma aplica el cambio en marcha. Si SDDM está atendiendo una sesión, detén solo la unidad de inicio para cortarla y vuelve a iniciarla después.

```sh
sudo systemctl stop vano-inicio.service  # Solo si hay una sesión en SDDM
~/.local/bin/vano revocar permitir-movil "S26 Ultra"
sudo systemctl start vano-inicio.service  # Si la detuviste
```

Para quitar solo el acceso previo al inicio, abre **Este equipo**, apaga **Entrar también después de reiniciar** y autoriza el cambio en Linux.

Esto detiene las dos partes del acceso a SDDM y retira sus unidades, socket, ejecutable y entrada de KDE. Conserva el servicio de Plasma y los vínculos. Si falla la prueba, puedes iniciar sesión localmente. Desde otra consola o por SSH puedes cortar de inmediato el componente con `sudo systemctl disable --now vano-inicio.service` y después ejecutar la desinstalación. No hace falta reiniciar SDDM.

## Tres dedos en el panel táctil

En el Galaxy Book desliza tres dedos hacia abajo para trabajar en el portátil. Vano suelta las teclas y los botones y mantiene la sesión abierta. Con tres dedos hacia arriba vuelves a la misma ventana a pantalla completa. La pista aparece las tres primeras veces que Plasma puede mostrarla.

El gesto de vuelta requiere los atajos globales de KWin y estar en el escritorio y la actividad del visor. Con varias filas de escritorios, Plasma conserva sus gestos verticales. También puedes recuperar Vano desde la barra de tareas.

## Copiar y pegar

Durante la sesión, copia texto o una imagen en un equipo y pégalo en el otro. En el teléfono vuelve a Vano después de copiar. Android solo deja consultar el portapapeles cuando la aplicación tiene el foco. Para pegar en otra aplicación del teléfono, copia en la torre y cambia de aplicación sin cerrar la sesión.

Se admite texto Unicode de hasta 256 KiB en UTF-8 y PNG estático de hasta 4 MiB, 8192 píxeles por lado y 16.777.216 píxeles en total. Si una aplicación de Linux ofrece una imagen junto con su descripción en texto, se envía la imagen. No se transfieren archivos. En Plasma se necesita el protocolo Wayland de control de datos de KWin. El portapapeles no abre el diálogo «Control remoto».

Al conectar no se lee el contenido anterior. **Ctrl+V** en el visor solicita la selección vigente y espera hasta 300 ms para confirmar el pegado. Si la imagen sigue en tránsito, vuelve a pegar cuando llegue. Si se cruzan dos copias o el visor tiene una selección privada o incompatible, Vano omite Ctrl+V hasta que vuelvas a copiar contenido compatible. Esto afecta también a los atajos que usan esa combinación para otra función. Una copia privada hecha en la torre se puede pegar allí sin enviarla al visor.

Vano omite las copias marcadas como sensibles en Android o con pista de gestor de contraseñas en KDE. Los secretos sin marcar se comparten como cualquier texto.

Vano no guarda historial. Al desconectar retira su selección sin borrar una copia posterior. En Android, si la sesión termina en segundo plano, el texto queda como una copia normal y el enlace a la imagen caduca de inmediato. Las aplicaciones que ya pegaron una copia pueden conservarla.

## Sonido del escritorio

Al ver el escritorio, las aplicaciones del equipo remoto que siguen la salida predeterminada pasan al altavoz temporal **Vano**. El sonido sale por la salida predeterminada de PipeWire del visor. Una aplicación con salida fija puede requerir que la muevas a **Vano** en el mezclador del equipo remoto.

Si el equipo remoto no confirma el cambio de dispositivo en dos segundos, Vano avisa una vez y sigue intentándolo en segundo plano. Puedes seguir usando la imagen y el teclado. Si eliges otro dispositivo en el mezclador, se respeta tu elección.

Si ocultas el visor o pierde el foco, deja de sonar. El equipo remoto conserva **Vano** y suspende su monitor. Al volver se reproduce solo el audio nuevo. Al desconectar, WirePlumber vuelve a aplicar tu preferencia de salida, incluidos los cambios que hayas hecho durante la sesión. Si el visor pierde el altavoz y no recupera la reproducción en dos segundos, termina la sesión.

Con `vano abrir` en una terminal, `jitter_ms` muestra la reserva objetivo. Empieza en 30 ms en LAN y 60 ms en una ruta pública o con al menos 30 ms de ida y vuelta. Se ajusta hasta 80 ms. `local_us` estima la media desde el primer fragmento en el emisor hasta entregar el audio a PipeWire, sin el trayecto de red, el retardo del códec ni el del dispositivo. Los contadores acumulados `plc`, `skipped` y `underruns` indican bloques de 10 ms reconstruidos por Opus, bloques saltados y posibles faltas de datos en la reproducción según los búferes y el reloj de PipeWire.

## Micrófono del cliente

La entrada temporal **Vano** del equipo remoto usa el micrófono del equipo conectado. Cada conexión empieza con el micrófono habilitado si tiene permiso. Al activarse con el visor visible y enfocado, Vano solicita hasta dos segundos de audio para comprobar la entrada, incluso sin una aplicación de llamada o dictado abierta. Solo la selecciona como predeterminada si recibe señal. Si nadie la usa, pausa el envío. Una aplicación que tenga fijada otra entrada seguirá usándola. Al volver de Inicio, recuperar la ventana o cambiar de red se descartan los bloques pendientes y se respeta el silencio elegido en la sesión.

- En Linux usa **Ctrl+Alt+Mayús+B**. Si el sistema tiene silenciada la entrada local, Vano te avisa al solicitar audio. Elige un micrófono en el mezclador del visor. Si enlazas también el monitor de un altavoz o la entrada virtual de Vano, se silencia la mezcla para evitar que vuelva el sonido.
- En Android toca la ficha y concede el permiso de micrófono. Puedes denegarlo y usar el escritorio igual. Abre el teclado y toca el micrófono junto al botón de la cámara. El icono tachado indica que está apagado o sin permiso. Si Android deja de preguntar, habilita el permiso en los ajustes de Vano.

Si se corta la conexión, durante los 20 segundos de reserva la entrada permanece en silencio. Al terminar se retira la entrada y WirePlumber vuelve a aplicar tu elección. Vano cambia solo la entrada efectiva y respeta una nueva preferencia manual. No guarda muestras. La voz viaja por la misma conexión QUIC en Opus mono a 48 kHz y 24 kb/s, con bloques de 10 ms y redundancia en banda. El contador `mic` del emisor muestra los bloques recibidos, los huecos (incluidos los que Opus puede reparar con el paquete siguiente), la estimación local y los vaciados de PipeWire. Para usar el micrófono actualiza ambos extremos, incluido el APK.

## Cámara del cliente

Al conectar, la cámara queda habilitada si tiene permiso. Elige **Vano** en la videollamada de la torre. Solo se abre la cámara del cliente mientras una aplicación la usa y el visor tiene el foco. Al ocultarlo, ir a Inicio o desactivar la cámara, la aplicación de la torre recibe negro. El micrófono se controla por separado.

- En el Galaxy Book y el MSI, **Ctrl+Alt+Mayús+W** activa o desactiva la cámara predeterminada de PipeWire. Si el Galaxy Book indica bloqueo, usa **Fn+F11** para desbloquearla. Vano respeta ese bloqueo.
- En el teléfono, permite usar la cámara frontal al conectar por primera vez. Si deniegas el permiso, puedes seguir usando el escritorio. Abre el teclado y toca la cámara junto al micrófono para volver a pedirlo o cambiar el interruptor. Si Android deja de preguntar, habilita el permiso en los ajustes de Vano.

La torre necesita el dispositivo virtual **Vano** en `/dev/video10`, con `v4l2loopback` y `exclusive_caps=1`. Si falta o se desconecta, Vano avisa una vez y vuelve a buscarlo durante la sesión, con pausas de hasta 2 segundos. Cuando aparece se anuncia una cámara de 640×480 a 30 fps y al cerrar se retira la captura. Chrome y Firefox la detectan directamente por V4L2. Si está ocupada, cierra la otra llamada. Las aplicaciones que solo usan PipeWire pueden no detectarla.

Si falla la cámara del teléfono, Android vuelve a intentarlo con pausas de 1 a 8 segundos mientras haya demanda y permiso. Una nueva petición puede abrirla de inmediato.

El vídeo viaja por la misma conexión QUIC, en H.264. Vano no guarda imágenes. Cualquier aplicación de la torre con acceso a la cámara virtual puede solicitar vídeo mientras la cámara esté habilitada y el visor tenga el foco.

## Instalar o actualizar

Instala [el paquete con Discover](#instalar-vano-en-linux) primero en la torre y luego en cada portátil. La torre sigue actualizándose a mano con ese paquete. Comprueba el [acceso a SDDM](#instalación-opcional-en-la-torre) si lo usas. Instala el [APK](corte-s26.md#compilar-e-instalar) si falta o si es anterior al corte de pantalla del S26. Conserva la firma, los vínculos y los datos de la aplicación.

El paquete guarda el ejecutable inicial en `/usr/lib/vano/vano`. Cada cuenta utiliza `~/.local/bin/vano`, la ruta registrada en KWin. La copia del paquete sustituye a la de usuario si tiene un número de versión superior o si la anterior era de prueba sin numerar. Si el número es igual y la revisión coincide, o la copia personal es más reciente, se conserva la de usuario. Dos revisiones distintas con el mismo número bloquean la sustitución.

### Preparar una entrega

Desde un [entorno de compilación](corte-1.md#compilar-en-la-torre) en Ubuntu 26.04 amd64 con `dpkg-dev`, `appstream` y `desktop-file-utils`, usa una revisión limpia con el historial completo.

```sh
linux/empaquetar.sh
```

El resultado queda en `target/Vano.deb`. La versión es el número de commits. El campo `X-Vano-Commit` identifica la revisión completa. El guion también acepta la ruta de un ejecutable numerado ya compilado. Usa `dpkg-shlibdeps` para calcular las dependencias, valida los metadatos y construye el paquete con `dpkg-deb`.

Para una instalación manual sin paquete, `./vano instalar torre` activa el servicio y la distribución. `./vano instalar visor` deja el acceso apagado la primera vez y conserva la elección en las actualizaciones. `linux/instalar.sh` mantiene las órdenes anteriores. El paquete adopta ambos modos. Una instalación nueva desde Discover empieza como visor y puede recibir conexiones.

El Galaxy Book y el MSI emiten por VA-API y la torre por NVENC. Vano prefiere HEVC 4:4:4 si ambos extremos lo admiten, seguido de HEVC 4:2:0 y H.264. La torre recibe por NVDEC y los portátiles por VA-API. Si falla el controlador del visor, prueba `~/.local/bin/vano abrir MSI --cpu` con el nombre de tu destino.

### Actualizaciones automáticas en el Galaxy Book y el MSI

Revisa `~/.local/bin/vano equipos` en el portátil. La línea **actualizaciones** identifica el único origen autorizado. Si falta, no hay ninguno. **El origen podrá ejecutar programas con tu cuenta.** Antes de autorizarlo, compara la huella de **conectar** con la que muestra `~/.local/bin/vano identidad` en la torre.

Al actualizar desde una versión anterior, Vano conserva el origen que elegiste. Si no habías elegido uno, conserva una sola vez la confianza que ya tenía **conectar Torre** cuando su misma huella figuraba en **permitir**. Los vínculos nuevos siempre requieren una autorización aparte, aunque se llamen Torre y tengan acceso en ambos sentidos.

| Acción en el portátil | Orden |
|---|---|
| Autorizar los ejecutables de Torre sin conceder acceso al escritorio | `~/.local/bin/vano actualizaciones permitir Torre` |
| Dejar el portátil sin origen de actualizaciones | `~/.local/bin/vano actualizaciones revocar` |
| Comprobar ahora | `systemctl --user start vano-actualizar.service` |
| Ver el resultado | `journalctl --user -u vano-actualizar.service` |
| Consultar la versión instalada | `~/.local/bin/vano --version` |
| Desactivar la comprobación automática | `systemctl --user disable --now vano-actualizar.timer` |
| Volver a activarla | `systemctl --user enable --now vano-actualizar.timer` |

Si el destino se llama de otra forma, sustituye `Torre` por su nombre exacto al autorizarlo. Puedes cambiar o revocar el origen con la escucha encendida o apagada. Al revocarlo queda sin origen hasta que vuelvas a elegir uno. Para suspender todas las comprobaciones automáticas desactiva el temporizador. Una operación ya iniciada puede terminar.

El temporizador se activa al instalar esta función y conserva tu elección al repetir la instalación. Comprueba unos minutos después de iniciar Plasma y después cada hora. Si cualquiera de los equipos tiene una sesión, lo intenta en la próxima comprobación. Conserva apagada la escucha de un visor nuevo. Si estaba activa y el servicio nuevo falla al arrancar, Vano recupera la versión anterior y omite la entrega fallida en las consultas siguientes. Si se interrumpe el reemplazo, la siguiente comprobación ejecuta la recuperación. Una compilación con cambios sin commit indica `sin versión` y queda fuera de la actualización automática. Consulta el [diseño y los requisitos de las entregas](actualizaciones-linux.md).

## Añadir o retirar un equipo

### Retirar un vínculo

Para retirar el acceso de un computador o teléfono abre **Este equipo → Pueden entrar** y pulsa **Quitar** junto al nombre. Para borrar un destino, abre su menú en **Equipos** y elige **Olvidar**. Son permisos independientes. Para retirar ambos, repite la operación en el otro sentido.

En la terminal, consulta el nombre y el sentido con `~/.local/bin/vano equipos`. Cada orden retira solo ese sentido y conserva la llave del portal. La escucha de Plasma puede seguir encendida. Si estaba apagada, queda apagada.

- En el Galaxy Book, `~/.local/bin/vano revocar permitir MSI` quita el permiso de entrada del MSI.
- En el MSI, `~/.local/bin/vano revocar conectar "Galaxy Book"` borra el destino y sus rutas. Si era el origen de actualizaciones, también retira esa autorización.
- En la torre, usa el nombre exacto de la fila `permitir-movil` del teléfono que quieres quitar. Por ejemplo, `~/.local/bin/vano revocar permitir-movil "Teléfono 2"`. Si usas el acceso de inicio, consulta [cómo cortar una sesión en SDDM](#revocar-o-retirar-el-acceso-de-inicio).

Al retirar **permitir** o **permitir-movil**, la escucha de Plasma corta la sesión entrante de ese equipo, su reserva o su opción de reabrirla. Si avisa que el servicio no confirmó el cambio, el archivo ya está guardado. Comprueba la sesión antes de dar por terminado el acceso. Puedes cortarla desde la notificación. Para retirar también la confianza en los ejecutables de ese equipo, usa `~/.local/bin/vano actualizaciones revocar`.

### Vincular dos computadores

1. Actualiza Vano en ambos computadores y conéctalos a la misma red de confianza. Abre **Vincular equipo** en los dos. Tienes dos minutos. Si alguien está usando tu escritorio, espera a que termine o pulsa **Cortar**.
2. En **uno solo**, busca el otro computador en **En tu red** y pulsa **Vincular** o **Completar** si ya puedes entrar en un sentido. En el segundo, espera. Si falta en la lista, elige **Escribir dirección** en ambos. Escribe en uno la dirección que muestra el otro, sin puerto, y pulsa **Continuar**.
3. Si hay un nombre repetido o reservado, elige cómo guardar el equipo en tu lista. Compara los **ocho dígitos** en las dos pantallas. Si coinciden y reconoces la solicitud, pulsa **El código coincide** en **cada** computador. Si difieren, pulsa **No coincide**. Puedes cancelar mientras esperas la segunda aprobación.
4. Espera **Equipos vinculados** en ambos. Cada computador aparecerá como destino en **Equipos** y con permiso para entrar en **Este equipo**. Si el acceso está apagado, elige **Permitir el acceso** para encenderlo o **Listo** para dejarlo apagado.

Como alternativa, ejecuta `~/.local/bin/vano vincular` en ambos computadores. Escribe en uno el número del otro en la lista o su IPv4 local. Compara los códigos, escribe `coincide` en cada terminal o `no` para rechazar y espera **Vínculo guardado en ambos sentidos**. Con `cancelar` o **Ctrl+C** puedes salir antes del guardado. La terminal agrega un número a los nombres repetidos. Al repetir el alta se conservan los nombres y el puerto ya asignados a esa identidad.

Vincular permite entrar también a [SDDM](#entrar-después-de-un-reinicio) si lo tienes instalado. No habilita el servicio ni autoriza al otro equipo a suministrar actualizaciones. Si el servicio estaba activo, recarga los permisos. Si estaba apagado, [permite conexiones](#permitir-que-entren-a-tu-escritorio) cuando quieras recibirlas. Mientras vinculas, Vano reserva el escritorio y responde **ocupado** a nuevas sesiones.

**Si se corta la conexión**, Vano vuelve a buscar cuando el fallo ocurre durante el primer contacto. También puedes corregir una dirección mal escrita. Una vez iniciada la verificación, Vano cierra el intento por seguridad aunque el código todavía no se vea. Abre Vincular otra vez en ambos computadores y compara el código nuevo.

**Si se corta durante el guardado**, puede haber permisos activos en uno o ambos equipos. Repite la vinculación completa y compara el nuevo código. Si en ambos aparece **Ya vinculado**, abre **Escribir dirección** en los dos. Escribe en uno la dirección que muestra el otro y pulsa **Continuar**. Si Vano reconoce la dirección, compruébala y pulsa **Continuar** de nuevo. Vano completa lo pendiente por huella y actualiza la dirección local. Si ya no quieres dar acceso, revisa `vano equipos` y [retira los permisos](#retirar-un-vínculo) en ambos.

**Privacidad.** Usa una red de confianza. Mientras buscas, Vano anuncia por mDNS el nombre del computador y una pista de su huella. Los demás en esa red pueden verlos o imitar el anuncio. Solo el código comparado en ambas pantallas verifica el vínculo. Al elegir, recibir una solicitud, cancelar o caducar, Vano retira el anuncio. Avahi también lo retira si se cierra la terminal. Si cambias de red, la lista se renueva sin reiniciar los dos minutos. El alta usa UDP 48373 en interfaces físicas con IPv4 privada. No reenvíes ese puerto en el router. El escritorio sigue en UDP 48372 y exige un certificado autorizado.

### Dejar entrar al teléfono

En el computador abre **Este equipo** o **Vincular equipo** y pulsa **Dejar entrar al teléfono**. Sigue el [alta con código](corte-s26.md#alta-del-teléfono). Solo se concede permiso de entrada al teléfono. El escritorio queda reservado mientras comparas el código. Si el servicio estaba encendido, suspende su escucha habitual, atiende el alta en la red local y recupera la escucha al terminar, incluso al cancelar o si cierras la aplicación.

### Alternativa por terminal para huellas y teléfono

`vano vincular` requiere la versión nueva en ambos computadores. No pasa automáticamente al método anterior. Para dar permiso en un solo sentido por huellas o añadir un teléfono, sigue estos pasos.

Hazlo en la misma red de casa. Si instalaste el acceso a SDDM, detén también la escucha de inicio con `sudo systemctl stop vano-inicio.service` durante el alta. Cierra el visor y detén temporalmente la escucha en ambos equipos Linux con `systemctl --user stop vano.service`. Consulta los nombres y huellas con `~/.local/bin/vano equipos`. El alta dura dos minutos. Usa la dirección privada del equipo al que vas a entrar en las dos órdenes.

Para controlar el Galaxy Book desde el MSI, ejecuta la primera orden en el Galaxy Book y la segunda en el MSI. Sustituye la IP de ejemplo por la del Galaxy Book.

```sh
~/.local/bin/vano emparejar permitir 192.168.6.201:48372 MSI
~/.local/bin/vano emparejar conectar 192.168.6.201:48372 "Galaxy Book"
```

Compara las dos huellas completas y solo si coinciden escribe `aprobar` en ambos extremos. El visor guarda el nombre del destino y su dirección. Si omites el nombre al conectar, usa **Torre**. Para dar permiso en el otro sentido, repite el alta invirtiendo los papeles y usando la IP del otro equipo. Puedes conservar los vínculos anteriores de la torre.

- Para cambiar una dirección guardada en el visor, usa `~/.local/bin/vano rutas 192.168.6.201:48372 --equipo "Galaxy Book"`. En un portátil que ya estaba vinculado a la torre y aún no tiene su dirección, usa `~/.local/bin/vano rutas 192.168.4.27:48372 --equipo Torre`. Sustituye la IP de ejemplo.

Para añadir el teléfono por terminal, con las escuchas detenidas como se indica arriba, sigue estos pasos.

1. En la torre ejecuta `~/.local/bin/vano emparejar permitir-movil 192.168.4.27:48372 "S26 Ultra"`. Sustituye la dirección por la de la torre y elige un nombre libre para el teléfono.
2. Continúa solo en el teléfono. En **Vincular equipo**, escribe el nombre del computador y la misma dirección sin el puerto. Pulsa **Continuar**.
3. Compara los ocho dígitos del teléfono y la terminal. Si coinciden y reconoces la solicitud, toca **El código coincide** en el teléfono, escribe `aprobar` en la terminal y espera **Vínculo guardado**. Si difieren, cancela en el teléfono y usa **Ctrl+C** en la terminal.

En los equipos que ya aceptaban conexiones vuelve a iniciar la escucha con `systemctl --user start vano.service`. Si detuviste la de inicio, usa también `sudo systemctl start vano-inicio.service`. En un portátil nuevo, [habilita el acceso](#permitir-que-entren-a-tu-escritorio) si lo deseas.

## Torre, Galaxy Book y MSI desde el S26

Al actualizar el APK conserva los datos de la app. **Torre** mantiene su vínculo, las rutas, la escala y la MAC si ya se conocía. Para añadir **Galaxy Book** y **MSI**, repite estos pasos por separado con el teléfono en la misma red de casa que el portátil.

1. En el portátil abre **Este equipo → Dejar entrar al teléfono**. Cada portátil concede su propio permiso al S26.
2. En el S26 toca **Vincular equipo**, escribe el nombre y la dirección que muestra el portátil y pulsa **Continuar**. Si las dos pantallas muestran los mismos ocho dígitos, pulsa **El código coincide** en ambas antes de dos minutos. Si difieren, cancela en ambas.
3. Espera **Teléfono vinculado** y elige **Permitir el acceso** si está apagado. Toca la ficha en el teléfono. Para vincular la torre por primera vez usa el nombre **Torre** y su propia dirección. Solo esa ficha usa la ruta pública.

La última ficha elegida aparece primero y resaltada. Vano espera a que la toques. **Disponible** indica que el servicio respondió con la identidad guardada. **En uso** indica que está ocupado. **No responde** puede indicar que falta actualizar el servicio Linux para admitir la consulta. Puedes tocar la ficha igualmente. **Solo en casa** indica que el portátil requiere una ruta LAN directa. La consulta de estado no inicia el escritorio.

Si usas la escucha manual `vano permitir-movil`, **actualiza primero Vano en el equipo Linux**. En versiones anteriores, la consulta de estado que envía el teléfono al mostrar la lista puede cerrar esa escucha con «perfil incompatible» antes de que toques la ficha.

En **⋮** elige la escala, **Encender** si Vano conoce la MAC, u **Olvidar equipo** para borrar solo esa ficha del teléfono. Para revocar también el acceso, abre **Este equipo → Pueden entrar** en el computador y pulsa **Quitar** junto al nombre asignado al teléfono, por ejemplo **Teléfono 2**. También puedes [retirarlo por terminal](#retirar-un-vínculo).

Al entrar, un aviso recuerda que otras personas pueden ver la pantalla allí. Al reconectar, el teléfono recupera la última posición del puntero que usó en ese equipo, incluso si cambió la resolución.

## Afinado de texto

En una pantalla virtual de KWin, Vano reconoce el parpadeo por el tamaño de la barra, su posición y la regularidad de los cambios. A partir del tercer cambio sigue enviando el cursor sin prolongar el segundo de afinado de la imagen. El texto nuevo, una barra que se mueve o la falta de datos sobre la zona modificada conservan el afinado habitual.

En el emisor de Plasma, la opción experimental `VANO_REFINAMIENTO=entrada` aplaza las repeticiones opcionales tras una pulsación de botón, tecla o entrada de texto. La espera termina con la primera captura posterior, aunque venga de otra aplicación, o al cumplirse 250 ms desde la última pulsación. Está desactivada por defecto. Puede retrasar la mejora del detalle si la aplicación tarda en responder.

Para probarla en el servicio instalado, ejecuta `systemctl --user edit vano.service` y añade estas líneas en la zona editable.

```ini
[Service]
Environment=VANO_REFINAMIENTO=entrada
```

Cuando no haya una sesión en curso, aplica el cambio con `systemctl --user restart vano.service`. Para desactivarla, quita esa línea de entorno y vuelve a reiniciar el servicio.

## Fuera de casa

Desde fuera de casa solo se llega a la torre. Los portátiles reciben conexiones por la LAN de casa. El único reenvío que necesita Vano es UDP 48372 a ese mismo puerto de la torre. Conecta cada visor a la torre una vez por la LAN para aprender la IP pública y la dirección de Tailscale. El servicio acepta únicamente certificados vinculados. Protege las claves de cada equipo y revoca los perdidos. Los límites de intentos no impiden saturar el enlace. El instalador no cambia el router.

Vano prefiere la LAN directa, después la pública por la salida física predeterminada. Si cambia, consulta la IP a la misma torre por Tailscale y vuelve a conectar directamente. No hay relé. Evita los nodos de salida y las rutas de subred superpuestas. La torre requiere una interfaz física, sin puente, VLAN ni agregación. Si otro router oculta el origen por NAT, la torre solo ve la dirección traducida.

Si ambos extremos ven una IP pública y persiste la pérdida de paquetes, dos versiones compatibles pasan a enviar el vídeo en datagramas con paridad Reed–Solomon. La paridad se adapta a la pérdida medida, hasta el 25 % y 256 KiB por cuadro. Para proteger un cuadro de menos de 128 bytes se envían dos copias en lugar de paridad. Si faltan demasiados fragmentos, el visor conserva la última imagen sana y pide una nueva referencia (IDR). La LAN, la pantalla de inicio de sesión y las versiones anteriores conservan el vídeo por flujos fiables.

El servicio empieza con CUBIC. Si ve una IP pública, al pasar a datagramas activa BBR experimental de Quinn hasta la desconexión. Para volver a CUBIC y los flujos fiables sin FEC, añade `Environment=VANO_CONGESTION=cubic` en `[Service]` con `systemctl --user edit vano.service` y ejecuta `systemctl --user restart vano.service` cuando no haya una sesión activa. Para recuperar el cambio automático quita esa línea y reinicia el servicio.

Para comprobarlo desactiva el Wi‑Fi del teléfono durante la sesión y vuelve a activarlo. La torre reserva la pantalla durante 20 segundos al perder el enlace. Consulta `journalctl --user -u vano.service` para ver sesiones y tasa WAN. En Linux `~/.local/bin/vano abrir` muestra la ruta y el códec.

## Desinstalar

Si vas a volver a un visor antiguo, ten en cuenta que solo puede leer un destino llamado **Torre**. Si tienes más destinos o usan otros nombres, conserva la versión nueva para acceder a ellos. La desinstalación conserva la lista, pero el binario anterior no podrá abrirla.

Al quitar el paquete, Vano retira primero el acceso a SDDM si está instalado. Para quitar solo ese acceso, [apaga su interruptor](#revocar-o-retirar-el-acceso-de-inicio).

Cierra Vano y pulsa **Eliminar** en Discover. Confirma con **Continuar**. También puedes abrir de nuevo el archivo descargado para llegar a esa opción. Se detienen la escucha y las actualizaciones. La copia de usuario y sus accesos quedan desactivados mientras falte el paquete. Al reinstalar vuelves a disponer de tu identidad, vínculos, ajustes y origen autorizado. Puedes retirar esa autorización antes de desinstalar.

Solo para una instalación manual sin paquete, ejecuta `~/.local/bin/vano desinstalar`. El instalador restaura el ejecutable y el menú previos, si los había, y conserva los datos en `~/.local/state/vano`. Desinstalar la aplicación en Android borra el vínculo local. Retira también su autorización en la torre.
