# Gestor de servidores de V Rising

Aplicación de Rust para administrar servidores dedicados de V Rising en Windows x64. El ejecutable abre una ventana de escritorio propia. La interfaz usa Microsoft Edge WebView2, incluido en Windows 11 y disponible en Windows 10.

Además de crear, configurar y respaldar instancias, el gestor administra jugadores y permite **dar objetos** y **teletransportar personajes** mediante un complemento que instala automáticamente en el servidor.

## Requisitos

- Windows 10 u 11 x64 con Microsoft Edge WebView2.
- V Rising Dedicated Server instalado mediante SteamCMD o una instalación existente para importar.
- Para **Dar objetos** y **Teletransportar**: el servidor debe iniciarse desde el gestor. BepInEx se descarga automáticamente al preparar el complemento.
- Los jugadores usan su cliente habitual de V Rising; no necesitan instalar mods.
- Para compilar desde el código: Rust para Windows x64 con las herramientas de MSVC y el SDK de .NET 8 o posterior. El SDK se usa solo durante la compilación del complemento.

## Crear un servidor

1. Ejecutá **VRising Server Manager.exe**.
2. En el panel, elegí **Crear servidor** y asignale un nombre.
3. Pulsá **Instalar con SteamCMD**. La aplicación descarga SteamCMD desde Valve cuando lo necesita e instala el servidor dedicado de V Rising mediante Steam. El progreso aparece en **Registros → SteamCMD**.
4. En **Configuración**, elegí el preset, los puertos, el límite de jugadores y la contraseña si corresponde. Pulsá **Iniciar**. El estado pasa a **Activo · Listo para jugar** cuando el servidor confirma que terminó de cargar el mundo.

Cada instancia creada tiene su propia instalación, partida, configuración y puertos. Para jugar por LAN, tus amigos pueden conectarse a la IP del equipo anfitrión y al puerto de juego. Para acceso por Internet, configurá el firewall y, si corresponde, el reenvío de los puertos UDP de juego y consulta en tu router. La comunicación entre la ventana y el gestor permanece dentro de la aplicación.

## Importar una instalación

Elegí **Importar instalación**, indicá la carpeta que contiene `VRisingServer.exe` y la carpeta de datos usada por `-persistentDataPath`. Si está en `save-data` dentro de la misma instalación, dejá ese campo vacío.

La importación registra las rutas. Para iniciar desde el panel, primero cerrá esa instancia si está activa. Las instalaciones importadas conservan su método de actualización original. Al guardar ajustes en el panel, los archivos se escriben dentro de `Settings` de la carpeta de datos indicada. Si tu script anterior suministraba parámetros adicionales por línea de comandos, trasladá los ajustes correspondientes a los archivos de configuración antes de cambiar el método de arranque.

## Administrar y compartir

- **Estado** indica si la instancia está cargando el mundo, lista para jugar, activa fuera del gestor, detenida o pendiente de instalación. Una carga que no confirma el inicio a tiempo aparece como **Activo · Carga sin confirmar**.
- **Detener** y **Reiniciar** solicitan el apagado normal del proceso que arrancó el panel. Los servidores nuevos tienen RCON restringido al equipo local para este fin. Si la instancia no responde por RCON, el panel solicita el cierre desde su consola de Windows en segundo plano.
- **Crear respaldo** copia la carpeta de datos completa cuando la instancia está detenida. **Abrir carpeta de respaldos** abre en el Explorador los respaldos de la instancia seleccionada.
- **Configuración** edita puertos, visibilidad, contraseña y preset. La contraseña se puede mostrar, ocultar o copiar al portapapeles.
- **Reglas del mundo** permite buscar por nombre o descripción, filtrar por categoría y ajustar los valores con selectores, interruptores y campos numéricos. Si hay un preajuste activo, **Guardar como personalizado** usa sus reglas como base y guarda una copia de las reglas personalizadas anteriores si existían.
- **Jugadores** muestra los nombres y estados detectados en el registro de la instancia y las entradas de sus listas de acceso. Podés buscar por nombre o SteamID64, banear o quitar un baneo, y dar o retirar permisos de administrador. También podés gestionar un SteamID64 que todavía no aparezca en la lista. Una vez autorizado, el jugador activa sus permisos con `adminauth` en el juego. Reiniciá la instancia para garantizar la aplicación de los baneos.
- **Dar objetos** abre el catálogo de objetos para entregárselos a un jugador conectado. Ver [Dar objetos](#dar-objetos).
- **Teletransportar** mueve jugadores entre sí o hacia un punto del mapa de Vardoran. Ver [Teletransportar](#teletransportar).
- **Registros** muestra el tramo más reciente del log del servidor o de SteamCMD.
- Cerrar la ventana apaga el gestor y deja activas las instancias que iniciaste. Al abrirlo de nuevo, podés volver a gestionarlas. Los procesos de servidor y SteamCMD se ejecutan en segundo plano y sus registros se consultan en la ventana.
- Para compartir la aplicación, distribuí el ejecutable y esta guía. Cada persona ejecuta el panel en la computadora donde aloja sus servidores. Los perfiles, credenciales y partidas viven en `%LOCALAPPDATA%\VRisingServerManager` o en las carpetas importadas. Los respaldos contienen los archivos de configuración y partidas de esa instancia.

## Complemento de servidor

El ejecutable incluye el complemento `VRisingManager.Items.dll` para BepInEx. El gestor lo prepara en segundo plano al abrir **Dar objetos** o **Teletransportar**:

- Si la instancia está detenida, instala BepInEx y el complemento para que se activen en el próximo inicio.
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

Actualizá la versión de `Cargo.toml`, regenerá `Cargo.lock` con `cargo check` y ejecutá `cargo test --locked`. Tras integrar los cambios en `main` mediante un pull request, creá y subí una etiqueta que coincida con la versión. Por ejemplo, para la versión `0.5.0`:

```powershell
git tag -a v0.5.0 -m "V Rising Server Manager v0.5.0"
git push origin v0.5.0
```

GitHub Actions verifica el SDK de .NET, ejecuta las pruebas, compila el ejecutable de Windows x64 y publica el ZIP y su SHA-256 en Releases.
