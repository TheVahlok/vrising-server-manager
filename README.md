# Gestor de servidores de V Rising

Aplicación de Rust para administrar servidores dedicados de V Rising en Windows x64. El ejecutable abre una ventana de escritorio propia sin marco nativo, con barra superior integrada y redimensionado por bordes. La interfaz usa Microsoft Edge WebView2 (incluido en Windows 11 y disponible en Windows 10) con HTML, CSS y JavaScript embebidos en el ejecutable.

Además de crear, configurar y respaldar instancias, el gestor administra jugadores y permite **dar objetos** y **teletransportar personajes** mediante un complemento que instala automáticamente en el servidor.

## Requisitos

- Windows 10 u 11 x64 con Microsoft Edge WebView2.
- Conexión a Internet durante la preparación inicial de los servidores creados desde el gestor (SteamCMD, V Rising Dedicated Server y BepInEx), o una instalación existente para importar.
- Para **Dar objetos** y **Teletransportar**: el servidor debe iniciarse desde el gestor. En los servidores creados desde el panel, BepInEx y el complemento se instalan durante la preparación inicial; en los importados se preparan automáticamente cuando los necesitás.
- Los jugadores usan su cliente habitual de V Rising; no necesitan instalar mods.
- Para compilar desde el código: Rust para Windows x64 con las herramientas de MSVC y el SDK de .NET 8 o posterior. El SDK se usa solo durante la compilación del complemento.

## Crear un servidor

1. Ejecutá **VRising Server Manager.exe**.
2. En el panel, elegí **Crear servidor**, asignale un nombre y, si querés, elegí una **Carpeta base de instalación** opcional (por ejemplo en otro disco). Si la dejás vacía se usa la carpeta predeterminada del gestor; en cualquier caso el gestor crea dentro una subcarpeta propia `server-{id}` con el ID asignado. Pulsá **Guardar servidor**.
3. La instancia se registra y abre en **Configuración** mientras la preparación se ejecuta automáticamente en segundo plano: descarga e inicializa SteamCMD (si hace falta), instala el servidor dedicado de V Rising y agrega BepInEx con el complemento de jugadores. La preparación nunca inicia el juego. Las descargas de SteamCMD se turnan de a una entre instancias; el avance y las fases aparecen en el estado de la instancia y en **Registros → SteamCMD**, y el gestor no se cierra ni se actualiza a sí mismo mientras haya trabajo en curso.
4. Mientras se instala podés editar y guardar la **Configuración general** (nombre, puertos, contraseña, preset); se aplica en el próximo inicio. **Reglas del mundo** y el botón **Iniciar** quedan habilitados automáticamente al terminar la preparación, sin necesidad de iniciar ni volver a elegir la instancia. Si una etapa falla, la instancia ya creada conserva el aviso y los registros: corregí la causa y pulsá **Reintentar instalación con SteamCMD** para recuperarla.

Cada instancia creada tiene su propia instalación, partida, configuración y puertos. Para jugar por LAN, tus amigos pueden conectarse a la IP del equipo anfitrión y al puerto de juego. Para acceso por Internet, configurá el firewall y, si corresponde, el reenvío de los puertos UDP de juego y consulta en tu router. La comunicación entre la ventana y el gestor permanece dentro de la aplicación.

## Importar una instalación

Elegí **Importar instalación**, indicá la carpeta que contiene `VRisingServer.exe` y la carpeta de datos usada por `-persistentDataPath`. Si está en `save-data` dentro de la misma instalación, dejá ese campo vacío.

La importación registra las rutas. Para iniciar desde el panel, primero cerrá esa instancia si está activa. Las instalaciones importadas conservan su método de actualización original. Al guardar ajustes en el panel, los archivos se escriben dentro de `Settings` de la carpeta de datos indicada. Si tu script anterior suministraba parámetros adicionales por línea de comandos, trasladá los ajustes correspondientes a los archivos de configuración antes de cambiar el método de arranque.

## Administrar y compartir

- **Estado** indica la fase de preparación o instalación en curso, si la instancia está pendiente de preparación inicial, cargando el mundo, lista para jugar, activa fuera del gestor o detenida. Una carga que no confirma el inicio a tiempo aparece como **Activo · Carga sin confirmar**.
- **Detener** y **Reiniciar** solicitan el apagado normal del proceso que arrancó el panel. Los servidores nuevos tienen RCON restringido al equipo local para este fin. Si la instancia no responde por RCON, el panel solicita el cierre desde su consola de Windows en segundo plano.
- **Crear respaldo** copia la carpeta de datos completa cuando la instancia está detenida. **Abrir carpeta de respaldos** abre en el Explorador los respaldos de la instancia seleccionada.
- **Mover instalación** permite trasladar una instancia detenida y sin tareas a otra carpeta base (por ejemplo otro disco) eligiendo destino y confirmando explícitamente en un diálogo con origen, destino e impacto. Se crea siempre una subcarpeta nueva `server-{id}` (nunca fusiona ni sobrescribe carpetas existentes) y se conservan ID, configuración, partida, permisos, complementos, logs, respaldos y estado del túnel; si el ejecutable del túnel está dentro de la carpeta trasladada, su ruta se actualiza junto con el registro. En instalaciones importadas, los datos internos viajan con la instalación y los datos externos quedan en su carpeta asociada, manteniendo el carácter importado. En la misma unidad el movimiento se hace por renombre con reversión si falla el registro; entre unidades se copia a carpeta temporal, se verifican rutas y contenido byte a byte, se publica y registra antes de tocar el origen, y el origen sólo se limpia tras confirmar que sigue igual y no está corriendo (si quedan restos o divergencias, se conservan y se avisa la ruta exacta).
- **Eliminar servidor** abre una confirmación con el impacto y requiere que la instancia esté detenida y sin tareas. Por defecto sólo la retira del gestor y conserva sus archivos, la partida y los respaldos en disco. En instancias creadas desde el gestor podés marcar explícitamente la opción para borrar también su instalación y su partida (los respaldos guardados fuera de esa carpeta se conservan); para borrar carpetas en ubicaciones base personalizadas se exige además el marcador interno de la instancia con su ID (o la regla de subcarpeta predeterminada del gestor para instalaciones anteriores). Las instalaciones importadas nunca tienen borrado automático de archivos y siempre conservan sus carpetas externas. Los identificadores de instancias eliminadas no se reutilizan.
- **Configuración** edita puertos, visibilidad, contraseña y preset. Se puede guardar con la instancia detenida (incluso durante su preparación inicial) y los cambios se aplican en el próximo inicio. La contraseña se puede mostrar, ocultar o copiar al portapapeles.
- **Reglas del mundo** permite buscar por nombre o descripción, filtrar por categoría y ajustar los valores con selectores, interruptores y campos numéricos una vez que la preparación instaló los archivos base del juego. Si hay un preajuste activo, **Guardar como personalizado** usa sus reglas como base y guarda una copia de las reglas personalizadas anteriores si existían.
- **Jugadores** muestra los nombres y estados detectados en el registro de la instancia y las entradas de sus listas de acceso. Podés buscar por nombre o SteamID64, banear o quitar un baneo, y dar o retirar permisos de administrador. También podés gestionar un SteamID64 que todavía no aparezca en la lista. Una vez autorizado, el jugador activa sus permisos con `adminauth` en el juego. Reiniciá la instancia para garantizar la aplicación de los baneos.
- **Dar objetos** abre el catálogo de objetos para entregárselos a un jugador conectado. Ver [Dar objetos](#dar-objetos).
- **Teletransportar** mueve jugadores entre sí o hacia un punto del mapa de Vardoran. Ver [Teletransportar](#teletransportar).
- **Registros** muestra el tramo más reciente del log del servidor o de SteamCMD.
- Al cerrar la ventana con **X** o **Alt+F4**, el panel se oculta en el área de notificación de Windows (puede quedar en los iconos ocultos según la configuración de Windows). Las tareas en curso continúan y los servidores no se detienen. Hacé clic en el icono del área de notificación (o activalo con teclado y Enter) o elegí **Abrir gestor** en su menú contextual para restaurar el panel; **Salir del gestor** cierra la aplicación y respeta el bloqueo si hay una operación en curso, sin detener servidores ni túneles. Al abrir el gestor de nuevo, podés volver a gestionar las instancias activas. Los procesos de servidor y SteamCMD se ejecutan en segundo plano y sus registros se consultan en la ventana.
- Para compartir la aplicación, distribuí el ejecutable y esta guía. Cada persona ejecuta el panel en la computadora donde aloja sus servidores. Los perfiles, credenciales y partidas viven en `%LOCALAPPDATA%\VRisingServerManager` o en las carpetas importadas. Los respaldos contienen los archivos de configuración y partidas de esa instancia.

## Red, túnel genérico y diagnóstico UDP

En la pestaña **Red y túnel** tenés una sugerencia externa opcional (por ejemplo Playit, que el gestor **no descarga, no instala, no registra ni integra por API**) y una integración genérica para un cliente de túnel que ya tengas instalado:

- **Ejecutable y argumentos explícitos**: indicás una ruta absoluta a un `.exe` y sus argumentos uno por línea, sin invocar shell. Podés usar `{game_port}` y `{query_port}` dentro de un argumento para insertar los puertos configurados de la instancia.
- **Alcance de procesos**: está pensado para clientes en primer plano (que permanezcan corriendo como proceso hijo directo). Clientes que se desprenden como servicio de Windows o que lanzan procesos independientes y cierran el proceso inicial no son soportados por este modo.
- **Ciclo de vida**: arranca después de que inicia el servidor (si está habilitado) y se apaga después de un apagado exitoso del servidor al **Detener** o **Reiniciar**, y también si el proceso del servidor cae. Un proceso supervisor oculto del propio gestor (`--tunnel-helper`) conserva el handle del cliente y supervisa la identidad exacta del servidor (PID, hora de creación y ejecutable). Si cerrás el panel con el servidor activo, el servidor y el túnel siguen funcionando y se reenganchan al volver a abrir. Mientras viva un helper de túnel (usa la imagen del ejecutable del gestor), la actualización automática del gestor queda bloqueada con un aviso explicativo. Guardar cambios con el túnel activo avisa que se aplican al reiniciar.
- **Endpoint público**: el gestor nunca adivina el endpoint desde STUN. Sólo lo detecta si el cliente imprime en su salida local una línea completa con el formato exacto `PUBLIC_UDP_ENDPOINT=host:port` (por ejemplo, `PUBLIC_UDP_ENDPOINT=tunel.example.com:25565`). Si el cliente no lo publica, muestra el fallback manual `host:puerto` configurado por vos identificado como manual no verificado, o **No detectado**. En el diagnóstico de red, las IPs de un hostname se resuelven bajo pedido fuera del lock del gestor y se muestran por separado del `host:puerto`.

### Diagnóstico UDP (sólo lectura, bajo pedido)

- **STUN IPv4**: al pulsar **Diagnosticar ahora** se consulta un servidor STUN público de sólo lectura (formato RFC 8489, verificando tipo de mensaje, cookie mágica, transaction ID y `XOR-MAPPED-ADDRESS` IPv4, con tiempo límite acotado). El puerto mapeado pertenece a un socket local efímero de la consulta: **no es el puerto de juego ni el de consulta**.
- **Posible CGNAT / NAT**: la comparación con la IP WAN del router es **manual** (opcional: ingresás la IPv4 WAN vos). Rango `100.64.0.0/10` (RFC 6598) es indicio fuerte de CGNAT; una WAN privada distinta sugiere NAT aguas arriba; una WAN pública distinta puede deberse a NAT aguas arriba, VPN, múltiples WAN o datos desactualizados; WAN coincidente con STUN **no garantiza** acceso público; sin WAN la comparación queda **indeterminada**. No se toca configuración del router ni del firewall.
- **Verificaciones locales**: se informan por separado para el puerto de juego y el puerto de consulta (puerto sin configurar, libre localmente, no disponible o instancia activa). Un bind local, STUN o una prueba dentro de la misma LAN **nunca** prueban accesibilidad pública.
- **Accesibilidad desde Internet**: sin observador externo, ambos puertos informan **«no verificado desde Internet»**. Para verificar de forma reproducible el **puerto de consulta** sin instalar nada, copiá `VRising Server Manager.exe` a otra PC en otra red y ejecutá en PowerShell:
  ```powershell
  & '.\VRising Server Manager.exe' --a2s-check 'IP_O_DOMINIO_PUBLICO' PUERTO_PUBLICO_CONSULTA
  ```
  Reemplazá ambos placeholders por el host y el puerto **públicos** de consulta (que pueden diferir del puerto local). La respuesta JSON (`scope: "query"`) confirma que respondió A2S_INFO desde esa red. Esto verifica **sólo el puerto de consulta**, nunca el puerto de juego: para el puerto de juego la verificación externa real es conectar con el cliente de V Rising desde otra red.

## Complemento de servidor

El ejecutable incluye el complemento `VRisingManager.Items.dll` para BepInEx. En las instancias nuevas se instala automáticamente durante la preparación inicial junto con el juego. En las instalaciones importadas (o si faltara en una instancia existente), el gestor lo prepara en segundo plano al abrir **Dar objetos** o **Teletransportar**:

- Si la instancia está detenida, instala BepInEx y el complemento para que se activen en el próximo inicio. Si ya hay mods ajenos o una instalación parcial de BepInEx, no los sobrescribe y muestra el motivo.
- Si la instancia está activa, pide confirmación antes de reiniciarla porque los jugadores conectados se desconectan.
- Si ya existe una versión anterior del complemento, intenta actualizarla durante el próximo arranque o reinicio habitual.
- BepInEx se descarga desde un paquete fijado y se verifica con su hash SHA-256 antes de extraerlo.
- El complemento se instala en `BepInEx/plugins/VRisingManager.Items.dll` dentro de la carpeta de la instancia. Su registro está en `BepInEx\LogOutput.log`.
- El complemento se comunica con el gestor mediante archivos locales de cada sesión; no necesita conexiones de red ni modificar el cliente de los jugadores.

Si la interfaz indica que el complemento no responde, revisá `BepInEx\LogOutput.log` de la instancia. Si una actualización del complemento falla, el servidor puede seguir iniciándose con la versión anterior y el panel muestra el aviso correspondiente.

### Dar objetos

En **Jugadores**, abrí **Dar objetos** en la fila del destinatario. Buscá por el nombre en español latino, seleccioná un objeto y ajustá la cantidad entre 1 y 1000. El servidor confirma cuánto entró al inventario del personaje conectado y avisa si el objeto no existe, el jugador está desconectado o falta espacio.

El catálogo cruza los identificadores de [Bloodcraft](https://github.com/mfoltz/Bloodcraft/tree/6cb7bce52690ff5d9fdbe0b8cc5ddefa14c19c85/Resources) con los nombres del archivo Latam del cliente de V Rising. El servidor verifica que el objeto exista en la versión instalada antes de entregarlo.

### Teletransportar

En **Jugadores**, el botón **Teletransportar** de un jugador conectado permite:

- **Traer hacia mí**: mueve al jugador seleccionado hasta tu personaje.
- **Ir hacia el jugador**: mueve tu personaje hasta el jugador seleccionado.
- **Enviar a otro jugador**: mueve al jugador seleccionado hasta otro jugador conectado.
- **Enviar a un punto del mapa**: mueve al jugador seleccionado a un punto de Vardoran.

Para las acciones personales, elegí tu personaje una vez por instancia; el gestor recuerda esa elección en el equipo. Los jugadores de origen y destino deben estar conectados. El botón **Ir a un punto del mapa**, en la pestaña **Jugadores**, permite elegir tu personaje y un destino sin partir de otro jugador.

El mapa es esquemático y usa los portales como referencias. [Coordenadas de los portales](https://gamesomg.com/v-rising-map/). Antes de mover a un personaje, el servidor comprueba que el punto esté dentro de los límites del mapa y busca una altura de terreno transitable; si no encuentra un lugar seguro, muestra un error y no teletransporta.

## Seguridad y datos

- La ventana del panel solo puede llamar a la API local del gestor dentro de la aplicación.
- Los servidores nuevos usan RCON con contraseña aleatoria y restringido al equipo local para las operaciones del panel.
- Los respaldos se guardan en `%LOCALAPPDATA%\VRisingServerManager\backups\<id>` cuando se crean desde el panel. La comprobación de actualizaciones consulta GitHub Releases.
- Las solicitudes al complemento usan archivos locales con nombres aleatorios y caducidad; el complemento valida SteamID64, rangos de coordenadas y existencia del objeto antes de actuar.

## Compilar

Instalá el SDK de .NET 8 o posterior para compilar el complemento que se incluye en el ejecutable. El SDK se usa durante la compilación; el ejecutable distribuido no lo requiere.

Con Rust para Windows x64 y las herramientas de compilación de MSVC instaladas:

```powershell
cargo test --locked
cargo build --release --locked
```

El binario queda en `target\release\vrising-server-manager.exe`. La interfaz y el complemento vienen incluidos en el ejecutable.

Para generar el paquete de distribución en Windows con PowerShell 7:

```powershell
./scripts/package-windows.ps1 -OutputDirectory artifacts
```

[Instrucciones oficiales de Stunlock para servidores dedicados](https://github.com/StunlockStudios/vrising-dedicated-server-instructions/blob/master/1.1.x-pc/INSTRUCTIONS.md)

## Descargas y actualizaciones

Las versiones estables para Windows x64 se publican en [GitHub Releases de TheVahlok](https://github.com/TheVahlok/vrising-server-manager/releases/latest). Extraé el ZIP completo y ejecutá **VRising Server Manager.exe**. Cada release publica el SHA-256 del ZIP.

Abrí **Actualizaciones** y elegí **Instalar actualización** cuando aparezca una versión nueva. El gestor descarga el paquete, verifica su SHA-256 y vuelve a abrirse con la nueva versión. Si la nueva versión no logra abrirse, el gestor restaura la anterior. La carpeta donde está el ejecutable debe permitir escritura. Los servidores en marcha, los perfiles y las partidas se conservan durante la actualización.

### Publicar una versión

Actualizá la versión de `Cargo.toml`, regenerá `Cargo.lock` con `cargo check` y ejecutá `cargo test --locked`. Incluí en el pull request un archivo como `.github/release-notes/v0.6.0.md` con un resumen de los cambios para quienes usan el gestor. Tras integrar el PR en `main`, creá y subí una etiqueta que coincida con la versión. Por ejemplo, para la versión `0.6.0`:

```powershell
git tag -a v0.6.0 -m "V Rising Server Manager v0.6.0"
git push origin v0.6.0
```

GitHub Actions verifica el SDK de .NET, ejecuta las pruebas, compila el ejecutable de Windows x64 y publica el ZIP y su SHA-256 en Releases. Si encuentra las notas de la versión, las muestra antes del detalle automático de GitHub.
