# Gestor de servidores de V Rising

Aplicación de Rust para administrar servidores dedicados de V Rising en Windows x64. El ejecutable abre una ventana de escritorio propia. La interfaz usa Microsoft Edge WebView2, incluido en Windows 11 y disponible en Windows 10.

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

- **Detener** y **Reiniciar** solicitan el apagado normal del proceso que arrancó el panel. Los servidores nuevos tienen RCON restringido al equipo local para este fin. Si la instancia no responde por RCON, el panel solicita el cierre desde su consola de Windows en segundo plano.
- **Crear respaldo** copia la carpeta de datos completa cuando la instancia está detenida. **Abrir carpeta de respaldos** abre en el Explorador los respaldos de la instancia seleccionada.
- **Configuración** edita puertos, visibilidad, contraseña y preset. **Reglas del mundo** permite buscar por nombre o descripción, filtrar por categoría y ajustar los valores con selectores, interruptores y campos numéricos. Si hay un preajuste activo, **Guardar como personalizado** usa sus reglas como base y guarda una copia de las reglas personalizadas anteriores si existían.
- **Jugadores** muestra los nombres y estados detectados en el registro de la instancia y las entradas de sus listas de acceso. Podés buscar por nombre o SteamID64, banear o quitar un baneo, y dar o retirar permisos de administrador. También podés gestionar un SteamID64 que todavía no aparezca en la lista. Una vez autorizado, el jugador activa sus permisos con `adminauth` en el juego. Reiniciá la instancia para garantizar la aplicación de los baneos.
- **Teletransportar** trae un jugador hacia vos, te lleva hacia él, lo envía a otro jugador o lo mueve a un punto elegido en el mapa de Vardoran. Para las acciones personales, elegí tu personaje una vez por instancia. El mapa es esquemático y usa los portales como referencias. El servidor consulta la altura y la colisión del terreno antes de aceptar el punto. [Coordenadas de los portales](https://gamesomg.com/v-rising-map/)
- **Registros** muestra el tramo más reciente del log del servidor o de SteamCMD.
- Cerrar la ventana apaga el gestor y deja activas las instancias que iniciaste. Al abrirlo de nuevo, podés volver a gestionarlas. Los procesos de servidor y SteamCMD se ejecutan en segundo plano y sus registros se consultan en la ventana.
- Para compartir la aplicación, distribuí el ejecutable y esta guía. Cada persona ejecuta el panel en la computadora donde aloja sus servidores. Los perfiles, credenciales y partidas viven en `%LOCALAPPDATA%\VRisingServerManager` o en las carpetas importadas. Los respaldos contienen los archivos de configuración y partidas de esa instancia.

## Dar objetos

En **Jugadores**, abrí **Dar objetos** en la fila del destinatario. Buscá por el nombre en español latino, seleccioná un objeto y ajustá la cantidad. El servidor confirma cuánto entró al inventario del personaje conectado.

El gestor prepara el complemento compartido en segundo plano al abrir **Dar objetos** o **Teletransportar**. Si necesita reiniciar un servidor activo, pide confirmación. Si la instancia ya tiene una versión anterior del complemento, el gestor intenta actualizarla durante el próximo arranque o reinicio habitual. El complemento comunica el resultado al gestor por archivos locales de cada sesión. Los jugadores usan su cliente habitual.

El catálogo cruza los identificadores de [Bloodcraft](https://github.com/mfoltz/Bloodcraft/tree/6cb7bce52690ff5d9fdbe0b8cc5ddefa14c19c85/Resources) con los nombres del archivo Latam del cliente de V Rising. El servidor verifica que el objeto exista antes de entregarlo.

## Compilar

Instalá el SDK de .NET 8 o posterior para compilar el complemento que se incluye en el ejecutable. El SDK se usa durante la compilación.

Con Rust para Windows x64 y las herramientas de compilación de MSVC instaladas:

```powershell
cargo build --release --locked
```

El binario queda en `target\release\vrising-server-manager.exe`. La interfaz viene incluida en el ejecutable.

[Instrucciones oficiales de Stunlock para servidores dedicados](https://github.com/StunlockStudios/vrising-dedicated-server-instructions/blob/master/1.1.x-pc/INSTRUCTIONS.md)

## Descargas y actualizaciones

Las versiones estables para Windows x64 se publican en [GitHub Releases de TheVahlok](https://github.com/TheVahlok/vrising-server-manager/releases/latest). Extraé el ZIP completo y ejecutá **VRising Server Manager.exe**. Cada release publica el SHA-256 del ZIP.

Abrí **Actualizaciones** y elegí **Instalar actualización** cuando aparezca una versión nueva. El gestor descarga el paquete, verifica su SHA-256 y vuelve a abrirse con la nueva versión. Si la nueva versión no logra abrirse, el gestor restaura la anterior. La carpeta donde está el ejecutable debe permitir escritura. Los servidores en marcha, los perfiles y las partidas se conservan durante la actualización.

### Publicar una versión

Actualizá la versión de `Cargo.toml` y regenerá `Cargo.lock` con `cargo check`. Tras integrar los cambios en `main`, creá y subí una etiqueta que coincida con la versión. Por ejemplo, para la versión `0.3.1`:

```powershell
git tag v0.3.1
git push origin v0.3.1
```

GitHub Actions prueba la versión, compila el ejecutable de Windows x64 y publica el ZIP y su SHA-256 en Releases.
