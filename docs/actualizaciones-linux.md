# Actualización de los visores Linux

## Origen y versión

La torre distribuye el mismo ejecutable Linux que instaló el usuario. El servicio de Plasma comprueba el modo `torre`, la identidad del archivo en ejecución y el SHA-256 que guardó el instalador. Quedan fuera SDDM, el móvil, los visores como distribuidores y los ejecutables de desarrollo fuera de la instalación. La torre y su copia de sistema se actualizan a mano.

El portátil acepta ejecutables de un único origen explícito. `vano actualizaciones permitir NOMBRE` guarda la huella de un destino ya vinculado en el archivo privado `actualizaciones`. `vano equipos` muestra el origen junto al destino. Tanto `vano actualizaciones revocar` como la baja de ese destino dejan el valor `ninguno`. Quitar un permiso de entrada al escritorio mantiene el origen de actualizaciones.

La migración se realiza una vez al consultar el origen o antes del primer cambio de vínculos o rutas, incluido el primer emparejamiento. Conserva cualquier origen explícito anterior. Si faltaba, solo hereda la huella que ya tenía el destino `conectar Torre` cuando esa misma huella figuraba en `permitir`, con cualquier nombre. En los demás casos guarda `ninguno`. Primero sincroniza el archivo y después marca la migración en `vinculos.lock`. Una interrupción entre ambos pasos conserva la elección escrita. El nombre Torre y las altas nuevas, incluso en ambos sentidos, nunca conceden este permiso.

Si vuelves a mano a la versión anterior, esa versión no reconoce `ninguno` y su orden `vano actualizaciones revocar` borra el archivo, lo que puede reactivar la confianza implícita en Torre.

La selección exige que la huella siga vinculada como destino. El servidor también exige un vínculo de entrada Linux. Las dos partes comprueban los certificados fijados en TLS mutuo. Autorizar un origen implica confiarle ejecución con la cuenta del usuario. Una torre comprometida puede distribuir código malicioso.

La CLI y la aplicación comparten un bloqueo de escritura breve sobre `vinculos.lock`. Lo liberan antes de pedir `Recargar()` por el bus de sesión a la escucha de Plasma. Si está apagada, queda apagada. La descarga vuelve a comprobar el origen antes de ejecutar la prueba de versión y antes de iniciar la instalación. Una operación que ya superó esa comprobación puede terminar.

Las entregas se compilan desde commits sucesivos de la rama integrada, con historial Git completo. El número es la cantidad de commits alcanzables desde HEAD, que crece al añadir descendientes. `vano --version` muestra ese número y el commit. Se exige un número superior y se rechazan empates entre commits distintos. Una recompilación del mismo commit requiere un nuevo commit para su distribución. Los árboles sin Git, con historial superficial, cambios preparados o sin preparar, o archivos sin seguimiento que Git no ignore, dan `sin versión` y quedan fuera de la actualización automática. No se debe publicar desde ramas divergentes o tras reescribir la historia.

## Consulta en reposo

`vano-actualizar.timer` activa una unidad de usuario independiente de la escucha. Comprueba la LAN y después la última IP pública verificada. Usa el puerto del vínculo, por defecto UDP 48372. No despierta a la torre, consulta Tailscale ni modifica las rutas. El saludo `U` va por una conexión QUIC aparte. La escucha lo desvía antes de negociar vídeo, anunciar una sesión o abrir una pantalla. Los servicios antiguos descartan el saludo.

Cada extremo toma la reserva exclusiva de escritorio de `Installation::claim`. Una sesión, su plazo de reconexión u otra actualización aplazan la operación. Durante la transferencia una conexión nueva puede recibir «equipo ocupado». La consulta y recepción tienen un plazo de 45 segundos. El visor conserva la reserva hasta confirmar el reinicio o restaurar la versión anterior.

En el primer flujo bidireccional, después del saludo autenticado, cada versión ocupa 61 bytes ASCII (20 dígitos, espacio, 40 dígitos hexadecimales). El visor envía su versión y, si existe, la última que rechazó por fallo de arranque. Después cierra su mitad. La torre responde con la suya. Solo si es superior y distinta de la rechazada añade tamaño en 8 bytes de mayor a menor peso, SHA-256 hexadecimal de 64 bytes y el ejecutable hasta el fin del flujo. El receptor vuelve a comprobar la versión y exige entre 1 byte y 128 MiB, longitud exacta, hash correcto y que `--version` coincida antes de sustituir el archivo.

## Sustitución y recuperación

El visor comparte un bloqueo de instalación con `linux/instalar.sh`. Comprueba la huella local, guarda un enlace duro `previo` al ejecutable y deja constancia de las dos huellas y el estado de la escucha en `pendiente`. El enlace duro comprueba que el directorio privado de instalación y el binario comparten sistema de archivos. Si falla la copia previa se conserva la instalación. El temporal `descarga` (0700) se sincroniza y se renombra atómicamente al destino. Se actualiza el inventario `vano.sha256`. La siguiente comprobación y la desinstalación limpian `descarga`, `registro` y `reponer` si quedaron tras una interrupción. La copia de desinstalación `vano.anterior` se mantiene aparte.

Si la escucha estaba activa, systemd espera hasta 15 segundos la señal de disponibilidad de Vano tras conectar al bus y abrir el puerto. Ante un fallo se guarda la versión exacta en `rechazada`, se restaura el binario anterior por renombrado y se repone su huella. Vano retira `pendiente` antes de recuperar la escucha para que un segundo fallo no bloquee el instalador. Una escucha apagada sigue apagada. Si se interrumpe el proceso con la operación pendiente, la próxima consulta arranca desde la copia anterior y completa la recuperación. El diario de las dos unidades registra las decisiones y los errores.

Todas las entradas de KDE identifican el mismo ejecutable por ruta y conservan las mismas interfaces de KWin. Tras actualizar, el nuevo binario instala el icono que lleva integrado y sincroniza los accesos y las acciones de Plasma con los destinos vinculados. Si la actualización llegó mediante una versión anterior a esta función, los accesos y el icono aparecen en la siguiente comprobación. Los cambios de permisos, dependencias o unidades requieren repetir el instalador.
