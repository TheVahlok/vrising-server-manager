# Gestor de servidores de V Rising

Aplicación de Rust para administrar servidores dedicados de V Rising en Windows x64. El ejecutable abre una ventana de escritorio propia. La interfaz usa Microsoft Edge WebView2, incluido en Windows 11 y disponible en Windows 10.

## Crear un servidor

1. Ejecutá **VRising Server Manager.exe**.
2. En el panel, elegí **Crear servidor** y asignale un nombre.
3. Pulsá **Instalar con SteamCMD**. La aplicación descarga SteamCMD desde Valve cuando lo necesita e instala el servidor dedicado de V Rising mediante Steam. El progreso aparece en **Registros → SteamCMD**.
4. En **Configuración**, elegí el preset, los puertos, el límite de jugadores y la contraseña si corresponde. Pulsá **Iniciar**. En **Registros → Servidor** podés ver cuándo termina de cargar el mundo.

Cada instancia creada tiene su propia instalación, partida, configuración y puertos. Para jugar por LAN, tus amigos pueden conectarse a la IP del equipo anfitrión y al puerto de juego. Para acceso por Internet, configurá el firewall y, si corresponde, el reenvío de los puertos UDP de juego y consulta en tu router. La comunicación entre la ventana y el gestor permanece dentro de la aplicación.

## Importar una instalación

Elegí **Importar instalación**, indicá la carpeta que contiene `VRisingServer.exe` y la carpeta de datos usada por `-persistentDataPath`. Si está en `save-data` dentro de la misma instalación, dejá ese campo vacío.

La importación registra las rutas. Para iniciar desde el panel, primero cerrá esa instancia si está activa. Las instalaciones importadas conservan su método de actualización original. Al guardar ajustes en el panel, los archivos se escriben dentro de `Settings` de la carpeta de datos indicada. Si tu script anterior suministraba parámetros adicionales por línea de comandos, trasladá los ajustes correspondientes a los archivos de configuración antes de cambiar el método de arranque.

## Administrar y compartir

- **Detener** y **Reiniciar** solicitan el apagado normal del proceso que arrancó el panel. Los servidores nuevos tienen RCON restringido al equipo local para este fin. Si la instancia no responde por RCON, el panel solicita el cierre desde su consola de Windows en segundo plano.
- **Crear respaldo** copia la carpeta de datos completa cuando la instancia está detenida. El resultado indica la ubicación del respaldo.
- **Configuración** edita puertos, visibilidad, contraseña y preset. **Reglas del mundo** permite buscar por nombre o descripción, filtrar por categoría y ajustar los valores con selectores, interruptores y campos numéricos. Si hay un preajuste activo, **Guardar como personalizado** usa sus reglas como base y guarda una copia de las reglas personalizadas anteriores si existían.
- **Administradores y bloqueos** admite un SteamID64 por línea. Reiniciá la instancia para aplicar los cambios.
- **Registros** muestra el tramo más reciente del log del servidor o de SteamCMD.
- Cerrar la ventana apaga el gestor y deja activas las instancias que iniciaste. Al abrirlo de nuevo, podés volver a gestionarlas. Los procesos de servidor y SteamCMD se ejecutan en segundo plano y sus registros se consultan en la ventana.
- Para compartir la aplicación, distribuí el ejecutable y esta guía. Cada persona ejecuta el panel en la computadora donde aloja sus servidores. Los perfiles, credenciales y partidas viven en `%LOCALAPPDATA%\VRisingServerManager` o en las carpetas importadas. Los respaldos contienen los archivos de configuración y partidas de esa instancia.

## Compilar

Con Rust para Windows x64 y las herramientas de compilación de MSVC instaladas:

```powershell
cargo build --release --locked
```

El binario queda en `target\release\vrising-server-manager.exe`. La interfaz viene incluida en el ejecutable.

[Instrucciones oficiales de Stunlock para servidores dedicados](https://github.com/StunlockStudios/vrising-dedicated-server-instructions/blob/master/1.1.x-pc/INSTRUCTIONS.md)

## Descargas y actualizaciones

Las versiones estables para Windows x64 se publican en [GitHub Releases de TheVahlok](https://github.com/TheVahlok/vrising-server-manager/releases/latest). Extraé el ZIP completo y ejecutá **VRising Server Manager.exe**. Cada release publica el SHA-256 del ZIP.

Desde **Actualizaciones → Buscar actualización** podés consultar la última versión estable, guardar el ZIP y verificarlo con el SHA-256 publicado por GitHub. Cerrá la ventana del gestor y extraé la versión nueva. Los perfiles y las partidas se conservan en sus carpetas de datos. Las instancias que estén funcionando pueden seguir activas.

### Publicar una versión

Actualizá la versión de `Cargo.toml` y regenerá `Cargo.lock` con `cargo check`. Tras integrar los cambios en `main`, creá y subí una etiqueta que coincida con la versión. Por ejemplo, para la versión `0.3.1`:

```powershell
git tag v0.3.1
git push origin v0.3.1
```

GitHub Actions prueba la versión, compila el ejecutable de Windows x64 y publica el ZIP y su SHA-256 en Releases.
