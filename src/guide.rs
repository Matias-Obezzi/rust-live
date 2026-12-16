//! Lo que dice «Cómo usar Rust Live». Cada tema son tarjetas con pasos y, si hay adónde ir, un botón: una sección de Ajustes
//! por su nombre, o una página del panel (empieza con /). Si cambia algo de la app que se nombra acá, se cambia también acá.

pub struct Card {
    pub title: &'static str,
    pub steps: &'static [&'static str],
    /// Qué dice el botón y qué abre.
    pub go: Option<(&'static str, &'static str)>,
}

const fn card(title: &'static str, steps: &'static [&'static str]) -> Card {
    Card { title, steps, go: None }
}
const fn with(title: &'static str, steps: &'static [&'static str], button: &'static str, opens: &'static str) -> Card {
    Card { title, steps, go: Some((button, opens)) }
}

pub const TOPICS: &[(&str, &[Card])] = &[
    ("Primeros pasos", &[
        with("Tu primer vivo", &[
            "Poné la clave de transmisión de cada plataforma en Ajustes → Plataformas.",
            "Con el + de Fuentes, agregá tu pantalla, tu juego o tu cámara.",
            "Hablá y fijate que se mueva la barra del micrófono en el Mezclador.",
            "Tocá Transmitir, en Controles. Arriba vas a ver «Al aire».",
        ], "Abrir Plataformas", "Plataformas"),
        with("¿Venís de OBS?", &[
            "Traé tus escenas, fuentes, filtros y audio desde Ajustes → General. En OBS no se cambia nada.",
        ], "Abrir General", "General"),
        card("Los puntos de arriba", &[
            "Juntan todo lo que está andando: transmisión, grabación, delay, red y bot.",
            "Verde: anda bien. Amarillo: está en eso, o conviene mirarlo. Rojo: está al aire, grabando o con un problema. Gris: apagado. Violeta: con delay.",
            "Pasá el mouse para ver el detalle, o tocalos para abrir su pantalla. En una ventana angosta, los que no entran van abajo.",
        ]),
    ]),
    ("Escenas y fuentes", &[
        card("Armar una escena", &[
            "Una escena es lo que se ve en un momento: «Jugando», «Charla», «Ya vuelvo». Se agregan con el + de Escenas y se cambian con un clic.",
            "Las fuentes son lo que hay adentro. También podés soltar una imagen, un video o un audio sobre la ventana.",
            "En la lista, la de arriba tapa a las de abajo. Arrastralas para cambiar el orden, o sobre otra escena para copiarlas ahí.",
        ]),
        card("Acomodar en la vista previa", &[
            "Arrastrá para mover y tirá de las esquinas para cambiar el tamaño. Con Alt recortás y con Ctrl se apaga el imán.",
            "Con las flechas movés de a un píxel, y con Shift de a diez. Supr quita la fuente elegida.",
            "Con clic derecho están las propiedades, los filtros y las transformaciones. Ctrl+Z deshace.",
        ]),
        card("Modo estudio", &[
            "Prepará una escena a la izquierda sin que se vea, y pasala al aire con Transición.",
            "Cómo cambia de una a otra se elige en el último botón de Controles.",
        ]),
    ]),
    ("Audio", &[
        card("El mezclador", &[
            "Con el + agregás el micrófono o el sonido de la PC, para que suenen en todas las escenas.",
            "Hablando normal, la barra tiene que llegar al amarillo y no al rojo. Doble clic en el volumen lo vuelve a 0 dB.",
            "En los tres puntos están los filtros: la eliminación de ruido y el compresor son los que más se notan en la voz.",
        ]),
        card("Audio avanzado", &[
            "Está en el engranaje del Mezclador: monitoreo para escucharte, retraso para emparejar la voz con la cámara y tecla para hablar.",
            "Las pistas separan el sonido. Por ejemplo, la música en una pista que no quede en el VOD de Twitch.",
        ]),
    ]),
    ("Transmitir", &[
        with("A varias plataformas", &[
            "Cargá cada clave en su pestaña de Ajustes → Plataformas.",
            "En el panel Plataformas, la tilde prende o apaga una sin cortar las demás.",
            "El título y la categoría se cambian con el lápiz de ese mismo panel.",
        ], "Abrir Plataformas", "Plataformas"),
        with("Que no se trabe", &[
            "Antes de empezar, probá tu subida en Ajustes → Bitrate: te recomienda cuánto mandar.",
            "Si «Pérdida» se pone en rojo, la subida no alcanza: bajá el bitrate o apagá una plataforma.",
        ], "Abrir Bitrate", "Bitrate"),
        card("Cerrar sin cortar", &[
            "Si cerrás la ventana en vivo, la transmisión sigue y Rust Live queda al lado del reloj.",
            "Un clic en ese ícono lo abre. Con clic derecho manejás el delay, cortás o salís.",
        ]),
    ]),
    ("Delay", &[
        with("Que no te vean en el momento", &[
            "Transmitiendo, tocá Activar delay en Controles o apretá Ctrl+Shift+F9.",
            "Mientras se juntan los segundos, tu audiencia ve el video o el texto que elijas. El punto de arriba se pone amarillo.",
            "Cuando queda violeta, ya salís con delay. Para sacarlo: Volver al vivo, o Ctrl+Shift+F10.",
        ], "Abrir Delay", "Delay"),
    ]),
    ("Chat y bot", &[
        with("El chat", &[
            "Los de Twitch y Kick llegan juntos. Se muestra u oculta con el botón Chat de arriba.",
            "Con clic derecho en un mensaje podés borrarlo, o poner timeout y ban.",
            "Con qué suena se elige en la campanita.",
        ], "Mostrar el chat", "/chat"),
        with("El bot", &[
            "Contesta comandos, manda mensajes cada tanto y banea frases. Tiene que ser moderador de tu canal.",
            "Se conecta en Ajustes → Plataformas, y se arma en Ajustes → Bot.",
        ], "Abrir Bot", "Bot"),
    ]),
    ("Pantallas", &[
        with("Chat, alertas y metas en tu escena", &[
            "En Pantallas armás lo que se ve arriba del juego: chat, alertas, marcos, textos y metas.",
            "Guardá y tocá «Agregar a la escena»: queda como una fuente más, que movés y agrandás.",
        ], "Abrir Pantallas", "/pantallas"),
    ]),
    ("Grabar", &[
        with("Grabación", &[
            "Tocá Grabar, en Controles. Anda a la vez que la transmisión, con su propia calidad.",
            "La carpeta, el formato y las pistas se eligen en Ajustes → Grabación.",
        ], "Abrir Grabación", "Grabación"),
        with("Guardar lo que acaba de pasar", &[
            "Prendé «Recordar los últimos segundos» en Controles. Cuando pase algo bueno, otro botón los guarda en un video, aunque no estés grabando.",
            "Conviene ponerle un atajo, así no salís del juego.",
        ], "Abrir Atajos", "Atajos"),
    ]),
    ("A tu gusto", &[
        card("Los paneles", &[
            "Se arrastran del título. Si soltás uno en el medio de otro, quedan en pestañas. El ancho se cambia del borde.",
            "Con Paneles, arriba, los mostrás, los ocultás o volvés al orden original.",
        ]),
        with("Stream Deck y celular", &[
            "Instalá los botones de Rust Live en tu botonera: escenas, audio, transmisión, delay y todo lo demás. O abrí el panel desde el celular.",
        ], "Abrir Stream Deck y celular", "Stream Deck y celular"),
        card("Si algo se cae", &[
            "Cada parte se vuelve a abrir sola y retoma la transmisión y la grabación. No hace falta que hagas nada.",
        ]),
    ]),
];
