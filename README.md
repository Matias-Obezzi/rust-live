# Rust Live

Estudio de streaming y grabación para Windows 10/11, hecho en Rust: escenas, multistream, delay, chat y bot en una sola app.

- **Fuentes**: pantalla, ventana o juego, juego por inyección (necesita OBS instalado), cámara, navegador (con transparencia), imagen, carrusel, video/audio/URL, texto, color, micrófono,
  audio del escritorio, audio de una aplicación y escenas adentro de escenas.
- **Efectos de video** de OBS: LUT, croma, clave de color, clave luma, corrección de color, desplazamiento, enfoque, escala, máscara,
  mapeo HDR, recorte, retardo de procesamiento y de video. También por escena, con modos de mezcla por fuente.
- **Efectos de sonido** de OBS: RNNoise, puerta de ruido, ganancia, compresor (con sidechain), limitador, expansor, compresor ascendente,
  ecualizador de 3 bandas, invertir polaridad y plugins VST 2. La mezcla lleva siempre un limitador: si todo suena junto, no distorsiona.
- **Transiciones**: corte, desvanecimiento, deslizar, barrer, por color, por luma y con video (stinger).
- **Salidas**: transmisión, grabación con hasta 6 pistas, guardar los últimos segundos, pista VOD aparte para Twitch y proyector.
- **Lienzo vertical**: un segundo video para TikTok, Shorts o Instagram, a la vez que el horizontal y con el mismo delay. Se prende en
  Ajustes → Transmisión, se acomoda en Estudio y sale a las plataformas marcadas como Vertical.
- **En vivo**: multistream, delay a demanda, chat unificado, bot, título y categoría, y pantallas con chat, alertas y metas para tus escenas.
- **A tu gusto**: los paneles se arrastran del título, se agrupan en pestañas al soltar uno en el medio de otro y se ensanchan del borde; escenas, fuentes y filtros se ordenan arrastrando.
- **Fuera de cámara**: en Ajustes → General se oculta la ventana de Rust Live de cualquier captura de pantalla.
- **Botonera**: botones para Stream Deck y StreamDock que manejan todo (transmitir, escenas, audio, delay, plataformas, título). Se instalan desde Ajustes → Stream Deck y celular.
- **obs-websocket 5**: otros controles se conectan como a OBS (los pedidos más usados, no todos).
- **Al lado del reloj**: si cerrás la ventana en vivo, la transmisión sigue. El ícono es verde sin delay, amarillo mientras se aplica y violeta con delay; con clic derecho se activa, se vuelve al vivo, se corta o se sale.
- **Todo a la vista**: la barra de arriba junta en puntos de color la transmisión, la grabación, el delay, la pérdida de red y el bot. Al tocar uno se abre su sección.
- **Guía adentro de la app**: con el `?` de arriba o F1. La primera vez se abre sola.

## Usarlo

Necesita `ffmpeg` (`winget install ffmpeg`, o `ffmpeg.exe` y `ffprobe.exe` al lado de `rust-obs.exe`) y WebView2, que ya viene con Windows 11.

Para armar la carpeta que anda en cualquier PC (pide Rust y Node):

```powershell
.\build.ps1
```

Queda en `dist\rust-obs`: un solo `rust-obs.exe`. Tus escenas, las sesiones y los registros se guardan en `%USERPROFILE%\.rust-obs`.

## Traer lo que ya tenías

**OBS**: en Ajustes → General, «Traer escenas de OBS…» y elegí la colección. Vienen escenas, grupos, fuentes, filtros, audio y transición; lo
que no existe acá (plugins, un segundo lienzo vertical) queda en la lista «Para revisar». A OBS no se le cambia nada y Ctrl+Z lo deshace.

**Plataformas, cuentas y pantallas de otra carpeta**: en Ajustes → General, tocá «Traer datos de otra carpeta…» y elegí la que tiene adentro `config.json`.
Si el programa de donde vienen sigue abierto, cerralo: compartirían las mismas sesiones de Twitch y Kick.

## Si algo se cae

Cada parte es un proceso aparte, y un guardián las vuelve a abrir:

| Se cae | Qué pasa |
|---|---|
| El estudio (la ventana, el motor o el audio) | El stream sigue con «Ya volvemos» hasta 3 minutos; vuelve solo y retoma transmisión, grabación y repetición |
| El delay y multistream | Vuelve en un segundo y reconecta las plataformas, con el delay que había. Las plataformas ven un corte corto |
| El panel web, el chat o el bot | Nada en el stream: vuelven solos |
| El guardián | El estudio abre otro, sin cortar nada |
| ffmpeg | La transmisión se reconecta y la grabación sigue en un archivo nuevo |
| Un plugin VST o una página web | El resto sigue; esa parte se vuelve a abrir |
| Se cuelga sin cerrarse | El video o el audio, a los 12 s; la ventana, a los 25 s: se reinicia el estudio |

«Ya volvemos» y el multistream andan con Ajustes → Transmisión en «Mis plataformas»; transmitiendo directo, el stream se corta y se reconecta solo.
Si el estudio se cae varias veces seguidas, abre en modo seguro: sin plugins VST ni páginas web.

## Manejarlo con una IA

Con la app abierta, un agente puede ver y cambiar las escenas, las fuentes, los filtros, los ajustes, las plataformas, el bot y las pantallas:

```powershell
claude mcp add --transport http rust-obs http://127.0.0.1:8080/mcp
```

La guía para el agente está en [llms.txt](llms.txt), y con la app abierta en `http://127.0.0.1:8080/llms.txt`. Lo que cambia se deshace
con Ctrl+Z. No ve tus claves ni puede conectar cuentas, moderar el chat o agregar plugins VST. Solo contesta a esta PC, sin pedir clave:
cualquier programa que corras acá puede usarlo.

## Lo que OBS tiene y esto no

Cámara virtual, filtros de NVIDIA Broadcast, Speex, VST 3, interactuar con una fuente de navegador y transiciones al mostrar u ocultar una fuente. El retardo de video llega a 500 ms y se transmite en H.264.

## Captura de juego

**Captura de ventana o juego** alcanza para casi todo. **Captura de juego (con OBS)** es para los que corren en pantalla completa exclusiva: mete en
el juego el gancho de OBS, usado desde donde está instalado. Muestra el juego sin el cursor. En los que tienen anticheat usá la primera: pueden bloquear la otra
o tomarla como trampa. Si otro programa ya está capturando el juego con ese gancho, usa la misma imagen.
Sin transmitir ni grabar, suelta el juego mientras jugás: en la vista previa queda la última imagen.

## Cómo está hecho

`engine.rs` compone en Direct3D 11 (`shaders.hlsl`, `filters.rs`), `audio.rs` mezcla con WASAPI (`dsp.rs`, `vst.rs`), `output.rs` graba con ffmpeg, `live.rs` transmite
y `ui.rs`/`dialogs.rs` son la interfaz, con egui. `guardian.rs` levanta las partes y `kit/` es lo que sale en vivo:
`core.rs` (delay y multistream), `rtmp.rs` (el envío a cada plataforma), `panel.rs`, `bot.rs`. `panel/` trae las páginas del panel (React) y las pantallas.
Pruebas: `cargo test`.

El diseño se inspira en [Midulive](https://github.com/midudev/midulive), sin usar su código.
