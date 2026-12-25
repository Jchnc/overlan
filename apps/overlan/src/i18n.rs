//! Typed translation catalog.
//!
//! Every user-visible string is a [`Key`]. The catalog is declared once by
//! the `catalog!` macro with an English and a Spanish text per key, so a
//! missing translation is a compile error. Texts may contain `{name}`
//! placeholders that [`Lang::tf`] fills in; the tests verify that both
//! languages use the same placeholders.

use overlan_ipc::FailureCode;
use serde::{Deserialize, Serialize};

/// A language the interface is available in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Lang {
    /// English.
    #[default]
    En,
    /// Spanish.
    Es,
}

impl Lang {
    /// Every language, in the order shown in the language picker.
    pub(crate) const ALL: [Self; 2] = [Self::En, Self::Es];

    /// The short code (`en`, `es`) other programs understand, such as the
    /// player's `OVERLAN_LANG`.
    #[must_use]
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
        }
    }

    /// The name of the language in that language.
    #[must_use]
    pub(crate) const fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Es => "Espa\u{f1}ol",
        }
    }

    /// Maps a locale tag such as `es-MX`, `es_ES.UTF-8` or `en-US` to a
    /// supported language.
    #[must_use]
    pub(crate) fn from_locale(tag: &str) -> Option<Self> {
        let primary = tag.split(['-', '_', '.']).next()?.to_ascii_lowercase();
        match primary.as_str() {
            "en" => Some(Self::En),
            "es" => Some(Self::Es),
            _ => None,
        }
    }

    /// The language to use when the user has not chosen one: the
    /// `OVERLAN_LANG` environment variable (development override), then the
    /// operating system locale, then English.
    #[must_use]
    pub(crate) fn detect() -> Self {
        std::env::var("OVERLAN_LANG")
            .ok()
            .and_then(|tag| Self::from_locale(&tag))
            .or_else(|| sys_locale::get_locale().and_then(|tag| Self::from_locale(&tag)))
            .unwrap_or_default()
    }

    /// The text of `key` in this language.
    #[must_use]
    pub(crate) const fn t(self, key: Key) -> &'static str {
        match self {
            Self::En => key.en(),
            Self::Es => key.es(),
        }
    }

    /// The text of `key` with every `{name}` placeholder replaced by the
    /// value paired with `name` in `args`.
    #[must_use]
    pub(crate) fn tf(self, key: Key, args: &[(&str, &str)]) -> String {
        fill(self.t(key), args)
    }

    /// The user-facing explanation of a failure code.
    #[must_use]
    pub(crate) const fn failure(self, code: FailureCode) -> &'static str {
        self.t(failure_key(code))
    }
}

/// Replaces `{name}` placeholders in `template`. Unknown placeholders are
/// left untouched.
fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = template.to_owned();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// The catalog entry that explains `code`.
#[must_use]
pub(crate) const fn failure_key(code: FailureCode) -> Key {
    match code {
        FailureCode::InvalidCode => Key::FailInvalidCode,
        FailureCode::CodeRejected => Key::FailCodeRejected,
        FailureCode::Unreachable => Key::FailUnreachable,
        FailureCode::NotJoined => Key::FailNotJoined,
        FailureCode::Offline => Key::FailOffline,
        FailureCode::Forbidden => Key::FailForbidden,
        FailureCode::NotFound => Key::FailNotFound,
        FailureCode::InvalidInput => Key::FailInvalidInput,
        FailureCode::AdapterFailed => Key::FailAdapterFailed,
        FailureCode::UpdateCheckFailed => Key::FailUpdateCheck,
        FailureCode::NoUpdate => Key::FailNoUpdate,
        FailureCode::UpdateFailed => Key::FailUpdateFailed,
        FailureCode::Busy => Key::FailBusy,
        FailureCode::Unsupported => Key::FailUnsupported,
        FailureCode::Internal => Key::FailInternal,
    }
}

macro_rules! catalog {
    ($($key:ident => ($en:expr, $es:expr),)+) => {
        /// A translatable string. Each variant is documented with its
        /// English text, which is prose, not code.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[allow(clippy::doc_markdown)]
        pub(crate) enum Key {
            $(
                #[doc = $en]
                $key,
            )+
        }

        impl Key {
            /// Every key, for completeness tests.
            #[cfg(test)]
            pub(crate) const ALL: &'static [Self] = &[$(Self::$key),+];

            const fn en(self) -> &'static str {
                match self {
                    $(Self::$key => $en,)+
                }
            }

            const fn es(self) -> &'static str {
                match self {
                    $(Self::$key => $es,)+
                }
            }
        }
    };
}

catalog! {
    // General
    Cancel => ("Cancel", "Cancelar"),
    Save => ("Save", "Guardar"),
    Copied => ("Copied", "Copiado"),
    Dismiss => ("Dismiss", "Cerrar"),
    Refresh => ("Refresh", "Actualizar"),
    LanguageLabel => ("Language", "Idioma"),
    ServiceLost => (
        "Lost contact with the Overlan service.",
        "Se perdi\u{f3} el contacto con el servicio de Overlan."
    ),
    RequestTimedOut => (
        "The Overlan service did not answer in time. Try again.",
        "El servicio de Overlan no respondi\u{f3} a tiempo. Int\u{e9}ntalo de nuevo."
    ),

    // Service unavailable
    UnavailableTitle => (
        "The Overlan service is not running",
        "El servicio de Overlan no est\u{e1} en ejecuci\u{f3}n"
    ),
    UnavailableBody => (
        "Overlan uses a small background service to manage your virtual network. It starts with your computer. If this message stays, restart your computer or reinstall Overlan.",
        "Overlan usa un peque\u{f1}o servicio en segundo plano para gestionar tu red virtual. Se inicia junto con el equipo. Si este mensaje no desaparece, reinicia el equipo o reinstala Overlan."
    ),
    IncompatibleTitle => ("Incompatible versions", "Versiones incompatibles"),
    IncompatibleBody => (
        "The Overlan service and this app are different versions. Update Overlan to the latest version.",
        "El servicio y la aplicaci\u{f3}n de Overlan son de versiones distintas. Actualiza Overlan a la \u{fa}ltima versi\u{f3}n."
    ),
    LinkFailedTitle => (
        "Cannot talk to the service",
        "No se puede hablar con el servicio"
    ),
    LinkFailedBody => (
        "The connection to the background service failed unexpectedly. Overlan keeps trying automatically.",
        "La conexi\u{f3}n con el servicio en segundo plano fall\u{f3} de forma inesperada. Overlan sigue intent\u{e1}ndolo autom\u{e1}ticamente."
    ),
    Reconnecting => ("Trying to reconnect\u{2026}", "Reintentando la conexi\u{f3}n\u{2026}"),

    // Onboarding
    OnboardTitle => ("Join your network", "\u{da}nete a tu red"),
    OnboardLead => (
        "Play LAN games with your friends, wherever they are. Paste the invite code the network owner sent you.",
        "Juega en red local con tus amigos, est\u{e9}n donde est\u{e9}n. Pega el c\u{f3}digo de invitaci\u{f3}n que te envi\u{f3} el propietario de la red."
    ),
    OnboardCodeLabel => ("Invite code", "C\u{f3}digo de invitaci\u{f3}n"),
    OnboardCodeHint => ("It starts with OVL1-", "Empieza por OVL1-"),
    OnboardCodePlaceholder => ("OVL1-\u{2026}", "OVL1-\u{2026}"),
    OnboardNameLabel => ("Your name", "Tu nombre"),
    OnboardNameHint => (
        "How your friends will see you (up to 32 characters).",
        "As\u{ed} te ver\u{e1}n tus amigos (hasta 32 caracteres)."
    ),
    OnboardNamePlaceholder => ("For example: Ana", "Por ejemplo: Ana"),
    OnboardJoin => ("Join", "Unirme"),
    OnboardJoining => ("Joining\u{2026}", "Conectando\u{2026}"),
    OnboardOwnerToggle => (
        "I'm creating this network (owner code)",
        "Estoy creando esta red (c\u{f3}digo de propietario)"
    ),
    OnboardOwnerHint => (
        "Use this only with the setup code you got when installing the server.",
        "Util\u{ed}zalo solo con el c\u{f3}digo de configuraci\u{f3}n que obtuviste al instalar el servidor."
    ),
    ErrCodeEmpty => ("Paste your invite code.", "Pega tu c\u{f3}digo de invitaci\u{f3}n."),
    ErrCodeFormat => (
        "That doesn't look like an Overlan invite code. It starts with OVL1-.",
        "Eso no parece un c\u{f3}digo de invitaci\u{f3}n de Overlan. Empieza por OVL1-."
    ),
    ErrNameEmpty => ("Enter a name.", "Escribe un nombre."),
    ErrNameTooLong => ("Use 32 characters at most.", "Usa 32 caracteres como m\u{e1}ximo."),

    // Status and header
    StatusOnline => ("Online", "En l\u{ed}nea"),
    StatusConnecting => ("Connecting\u{2026}", "Conectando\u{2026}"),
    StatusOffline => ("Offline", "Desconectado"),
    PowerConnect => ("Connect", "Conectar"),
    PowerDisconnect => ("Disconnect", "Desconectar"),
    PowerCancel => ("Cancel connecting", "Cancelar la conexi\u{f3}n"),
    RoleOwner => ("Owner", "Propietario"),
    RoleMember => ("Member", "Miembro"),
    CopyAddress => ("Copy IP", "Copiar IP"),
    ServerLabel => ("Server", "Servidor"),
    Measuring => ("Measuring\u{2026}", "Midiendo\u{2026}"),
    QualityTip => ("Your ping and losses to the Overlan server.\n+ **Under 70 ms**: great for playing.\n! **70 to 150 ms**: playable, some delay.\n! **Over 150 ms**: noticeable lag.\n> Lag in a game is about your ping plus the host's.", "Tu ping y p\u{e9}rdidas hacia el servidor de Overlan.\n+ **Menos de 70 ms**: ideal para jugar.\n! **De 70 a 150 ms**: se puede jugar, con algo de retraso.\n! **M\u{e1}s de 150 ms**: lag notable.\n> El lag en una partida es m\u{e1}s o menos tu ping m\u{e1}s el de quien hostea."),
    TransportUdp => ("UDP", "UDP"),
    TransportUdpTip => ("How your traffic travels.\n+ **UDP**: fast, the best option for games.", "C\u{f3}mo viaja tu tr\u{e1}fico.\n+ **UDP**: r\u{e1}pido, lo ideal para jugar."),
    TransportTcp => ("TCP fallback", "TCP de respaldo"),
    TransportTcpTip => ("How your traffic travels.\n! **TCP**: your network blocks UDP, so Overlan falls back to TCP.\n> It works, with a bit more lag.", "C\u{f3}mo viaja tu tr\u{e1}fico.\n! **TCP**: tu red bloquea UDP, as\u{ed} que Overlan usa TCP.\n> Funciona, con algo m\u{e1}s de lag."),
    ProblemTitle => ("Something needs attention", "Algo requiere tu atenci\u{f3}n"),

    // Members
    PathDirect => ("Direct", "Directa"),
    PathShortcut => ("Shortcut", "Atajo"),
    LastSeen => ("Seen {ago}", "Visto {ago}"),
    PathVia => ("Shortcut via {name}", "Atajo por {name}"),
    PathRelayLong => ("Through the server", "Por el servidor"),
    ReasonMeasuring => ("Measuring every route to pick the fastest.", "Midiendo cada ruta para elegir la m\u{e1}s r\u{e1}pida."),
    ReasonOnly => ("The only route that works right now.", "Es la \u{fa}nica ruta que funciona ahora."),
    ReasonFastest => ("The fastest route right now.", "Es la ruta m\u{e1}s r\u{e1}pida ahora mismo."),
    ReasonSwitched => ("Moved to this route because it was clearly faster.", "Se cambi\u{f3} a esta ruta porque era claramente m\u{e1}s r\u{e1}pida."),
    ReasonReplaced => ("Moved to this route because the previous one stopped working.", "Se cambi\u{f3} a esta ruta porque la anterior dej\u{f3} de funcionar."),
    ReasonConfirming => ("{path} looks faster. Confirming: {count} of {needed} checks.", "{path} parece m\u{e1}s r\u{e1}pida. Comprobando: {count} de {needed} pruebas."),
    ReasonHolding => ("{path} is faster. Switching in {secs} s, so the connection does not jump back and forth.", "{path} es m\u{e1}s r\u{e1}pida. Cambia en {secs} s, para que la conexi\u{f3}n no salte de una ruta a otra."),
    RacingNote => ("A copy of the game data also travels the backup route; whichever arrives first is used.", "Una copia de los datos del juego tambi\u{e9}n viaja por la ruta de respaldo; se usa la que llegue primero."),
    DetailDirect => ("Direct route", "Ruta directa"),
    RoleInUse => ("In use", "En uso"),
    RoleCopies => ("Backup copy", "Copia de respaldo"),
    RoleStandby => ("Standby", "En espera"),
    PathDead => ("Not responding", "No responde"),
    DirectOpen => ("Open", "Abierta"),
    DirectPunching => ("Opening\u{2026}", "Abriendo\u{2026}"),
    DirectManyDoors => ("Opening through a strict router (attempt {n})", "Abriendo a trav\u{e9}s de un router estricto (intento {n})"),
    DirectRetrying => ("Not open. Next try in {secs} s", "No abierta. Pr\u{f3}ximo intento en {secs} s"),
    DirectBothStrict => ("Not possible: both routers are strict", "No es posible: ambos routers son estrictos"),
    DirectUnavailable => ("Not available", "No disponible"),
    StatLoss => ("Loss", "P\u{e9}rdida"),
    StatTransport => ("Connection", "Conexi\u{f3}n"),
    StatJitter => ("Ping variation", "Variaci\u{f3}n del ping"),
    StatScore => ("Score", "Puntaje"),
    TheirRouter => ("Their router", "Su router"),
    YourRouter => ("Your router", "Tu router"),
    NatStrict => ("Strict", "Estricto"),
    NatEasy => ("Normal", "Normal"),
    NatChecking => ("Checking\u{2026}", "Comprobando\u{2026}"),
    TheirServerPing => ("Their ping to the server", "Su ping al servidor"),
    PathChanges => ("Route changes (5 min)", "Cambios de ruta (5 min)"),
    NextSwitch => ("Next change allowed in", "Pr\u{f3}ximo cambio de ruta en"),
    NextSwitchNow => ("now", "ya"),
    OnPathFor => ("On this route for", "En esta ruta desde hace"),
    TheirApp => ("Their version", "Su versi\u{f3}n"),
    AppOlderTip => ("The version of Overlan they run.\n+ **Green**: the same as yours.\n! **Amber**: a different one; games together need the same version.\n> Overlan updates itself; it is enough to keep it open.", "La versi\u{f3}n de Overlan que usa.\n+ **Verde**: la misma que la tuya.\n! **\u{c1}mbar**: otra distinta; para jugar juntos hace falta la misma.\n> Overlan se actualiza solo; basta con tenerlo abierto."),
    Seconds => ("{n} s", "{n} s"),
    DiagnosticsSection => ("Diagnostics", "Diagn\u{f3}stico"),
    DiagnosticsText => ("A plain-text summary of this device, the server and every path. Paste it when something goes wrong.", "Un resumen en texto de este equipo, el servidor y cada camino. P\u{e9}galo cuando algo falle."),
    DiagnosticsCopy => ("Copy report", "Copiar informe"),
    AgoNow => ("just now", "hace un momento"),
    AgoMinutes => ("{n} min ago", "hace {n} min"),
    AgoHours => ("{n} h ago", "hace {n} h"),
    AgoDays => ("{n} d ago", "hace {n} d"),
    EmptyAloneTitle => ("Nobody else is online", "No hay nadie m\u{e1}s conectado"),
    EmptyAloneText => (
        "Your friends will show up here when they open Overlan.",
        "Tus amigos aparecer\u{e1}n aqu\u{ed} cuando abran Overlan."
    ),
    EmptyOfflineTitle => ("You are offline", "Est\u{e1}s desconectado"),
    EmptyOfflineText => (
        "Press Connect to join the network.",
        "Pulsa Conectar para entrar a la red."
    ),

    // Hosting
    HostCta => ("Announce a game", "Anunciar partida"),
    HostCtaTip => ("Tell the network you are hosting a game played over LAN.\n- For games outside the library: **Minecraft, Age of Empires**\u{2026}\n- Friends see the game and the **IP:port** to connect.\n> Library games announce themselves when you create a game.", "Avisa a la red de que abriste una partida en red local.\n- Para juegos fuera de la biblioteca: **Minecraft, Age of Empires**\u{2026}\n- Tus amigos ven el juego y la **IP:puerto** para conectarse.\n> Los juegos de la biblioteca se anuncian solos al crear partida."),
    HostNeedsConnection => (
        "Connect to announce a game",
        "Con\u{e9}ctate para anunciar una partida"
    ),
    HostGamePlaceholder => ("For example: Minecraft", "Por ejemplo: Minecraft"),
    HostPortPlaceholder => ("Optional", "Opcional"),
    HostPortHint => (
        "Only if the game asks for a port to join.",
        "Solo si el juego pide un puerto para unirse."
    ),
    HostAnnounce => ("Announce", "Anunciar"),
    HostStop => ("Stop", "Terminar"),
    HostingNow => ("Hosting {game}", "Tu partida: {game}"),
    ErrGameEmpty => ("Enter the name of the game.", "Escribe el nombre del juego."),
    ErrGameTooLong => ("Use 40 characters at most.", "Usa 40 caracteres como m\u{e1}ximo."),
    ErrPortInvalid => (
        "The port must be a number from 1 to 65535.",
        "El puerto debe ser un n\u{fa}mero del 1 al 65535."
    ),

    // Play
    PlayIntroTitle => ("Play with your friends", "Juega con tus amigos"),
    PlayChooseFolder => ("Choose folder", "Elegir carpeta"),
    PlaySearch => ("Filter by name", "Filtrar por nombre"),
    PlayChangeFolder => ("Change folder", "Cambiar carpeta"),
    PlayRescan => ("Scan the folder again", "Volver a buscar juegos"),
    PlayPickerTitle => ("Which consoles do you want to play?", "\u{bf}Con qu\u{e9} consolas quieres jugar?"),
    PlayPickerText => ("Each one is downloaded once. You can change this later in Settings.", "Cada una se descarga una sola vez. Puedes cambiarlo despu\u{e9}s en Ajustes."),
    PlayPickerGames => ("{n} games", "{n} juegos"),
    PlayPickerDownload => ("Download {size}", "Descargar {size}"),
    PlayPickerSkip => ("Not now", "Ahora no"),
    PlayTogetherRollback => ("Up to {n} players. Your friends join from Overlan and each plays on their own PC, as if in the same room. Friends without the game can play by watching your screen.", "Hasta {n} jugadores. Tus amigos se unen desde Overlan y cada uno juega en su PC, como en la misma sala. Quienes no tengan el juego pueden jugar viendo tu pantalla."),
    PlayTogetherGba => ("Up to {n} linked GBAs. Each player brings their own save, for trades and battles too. Friends without the game can play by watching your screen.", "Hasta {n} GBA enlazadas. Cada jugador usa su propia partida guardada, tambi\u{e9}n para intercambios y combates. Quienes no tengan el juego pueden jugar viendo tu pantalla."),
    PlayTogetherDs => ("Up to {n} DS consoles in local wireless play. Each player brings their own save. Works over the internet: every console runs on every PC and only the controls travel. Friends without the game can play by watching your screen.", "Hasta {n} DS en juego inal\u{e1}mbrico local. Cada jugador usa su propia partida guardada. Funciona por internet: todas las consolas corren en cada PC y solo viajan los controles. Quienes no tengan el juego pueden jugar viendo tu pantalla."),
    PlayTogetherShare => ("Up to {n} players on your screen, each with their own controller. Your friends do not need the game.", "Hasta {n} jugadores en tu pantalla, cada uno con su mando. Tus amigos no necesitan el juego."),
    PlayChoiceShare => ("Share screen", "Compartir pantalla"),
    PlayChoiceShareText => ("Up to {n} friends see your screen and play with their own controller. They do not need the game.", "Hasta {n} amigos ven tu pantalla y juegan con su propio mando. No necesitan el juego."),
    PlayChoiceSoloText => ("Just you, without a game room.", "Solo t\u{fa}, sin abrir una sala."),
    PlaySolo => ("Play alone", "Jugar solo"),
    PlayInstall => ("Install {console} \u{b7} {size}", "Instalar {console} \u{b7} {size}"),
    PlayInstallNote => ("Downloaded once; after that it starts right away.", "Se descarga una sola vez; despu\u{e9}s abre al instante."),
    PlayClose => ("Close game", "Cerrar juego"),
    PlayBusy => ("Close the game that is open first.", "Primero cierra el juego que est\u{e1} abierto."),
    PlayRooms => ("Games in progress", "Partidas en curso"),
    PlayRoomBy => ("{name}'s room", "Sala de {name}"),
    PlayJoin => ("Join", "Unirse"),
    PlayJoinGame => ("Join {game}", "Unirse a {game}"),
    PlayJoinFull => ("That game already has all its players.", "Esa partida ya tiene a todos sus jugadores."),
    PlayJoinGone => ("That game is no longer open.", "Esa partida ya no est\u{e1} abierta."),
    PlayUnpacking => ("A game is being unpacked: wait a moment.", "Se est\u{e1} descomprimiendo un juego: espera un momento."),
    PlayUnpackingGame => ("Unpacking {game}\u{2026} Only the first time; it opens by itself.", "Descomprimiendo {game}\u{2026} Solo la primera vez; se abre solo al terminar."),
    PlayUnpackFailed => ("The game could not be unpacked. Check there is free space on the disk.", "No se pudo descomprimir el juego. Revisa que haya espacio libre en el disco."),
    PlayJoinStarted => ("That game has already started. Ask your friend to create a new one.", "Esa partida ya empez\u{f3}. P\u{ed}dele a tu amigo que cree una nueva."),
    PlayJoinVersion => ("Your friend has another version of Overlan. Update both and try again.", "Tu amigo tiene otra versi\u{f3}n de Overlan. Actualicen los dos y prueben de nuevo."),
    PlayJoinFriendNewer => ("Your friend has a newer Overlan. Update yours and try again.", "Tu amigo tiene un Overlan m\u{e1}s nuevo. Actualiza el tuyo y prueben de nuevo."),
    PlayJoinFriendOlder => ("Your friend has an older Overlan. Ask them to update it (Settings, Updates) and try again.", "Tu amigo tiene un Overlan m\u{e1}s viejo. P\u{ed}dele que lo actualice (Ajustes, Actualizaciones) y prueben de nuevo."),
    PlayInstallFailedNetwork => ("The download failed. Check your connection and try again.", "La descarga fall\u{f3}. Revisa tu conexi\u{f3}n y prueba de nuevo."),
    PlayInstallFailedDamaged => ("The download arrived damaged. Try again.", "La descarga lleg\u{f3} da\u{f1}ada. Prueba de nuevo."),
    PlayInstallFailedDisk => ("It could not be saved on this PC.", "No se pudo guardar en esta PC."),
    PlayInstalled => ("{console} is ready.", "{console} est\u{e1} listo."),
    PlayMissingPlayer => ("Overlan Play is missing. Install Overlan again.", "Falta Overlan Play. Instala Overlan de nuevo."),
    PlayPickerOneGame => ("1 game", "1 juego"),
    SettingsComponents => ("Consoles", "Consolas"),
    SettingsComponentsText => ("The emulator Overlan downloads for each console. Each one is downloaded once and can be removed at any time.", "El emulador que Overlan descarga para cada consola. Cada uno se descarga una vez y se puede quitar cuando quieras."),
    ComponentInstall => ("Install", "Instalar"),
    ComponentRemove => ("Remove", "Quitar"),
    BiosNeededTitle => ("This console needs its BIOS", "Esta consola necesita su BIOS"),
    BiosNeededText => ("The BIOS is the software inside your {console}. Choose the file you copied from it: a .bin, or the .zip that holds it. It stays on this PC.", "La BIOS es el software que trae tu {console}. Elige el archivo que copiaste de ella: un .bin, o el .zip que lo contiene. Se queda solo en esta PC."),
    BiosPick => ("Choose the BIOS file\u{2026}", "Elegir el archivo de BIOS\u{2026}"),
    BiosPickShort => ("Choose BIOS\u{2026}", "Elegir BIOS\u{2026}"),
    BiosPickTitle => ("The BIOS of your {console}", "La BIOS de tu {console}"),
    BiosReady => ("BIOS ready ({name})", "BIOS lista ({name})"),
    BiosReadyPlain => ("BIOS ready", "BIOS lista"),
    BiosAdded => ("BIOS added: you can play {console} now.", "BIOS a\u{f1}adida: ya puedes jugar {console}."),
    BiosNotBios => ("That file is not a {console} BIOS.", "Ese archivo no es una BIOS de {console}."),
    GamesFolder => ("Games folder", "Carpeta de juegos"),
    GamesFolderNone => ("Not chosen yet", "A\u{fa}n sin elegir"),
    DropTitle => ("Drop to add to your library", "Suelta para agregar a tu biblioteca"),
    DropText => ("Games, .zip files or whole folders. Switch keys, firmware and BIOS files too.", "Juegos, archivos .zip o carpetas enteras. Tambi\u{e9}n claves y firmware de Switch o BIOS."),
    EmptyDropTitle => ("Drag your games here", "Arrastra tus juegos aqu\u{ed}"),
    EmptyDropText => ("Game files, .zip files or whole folders. Overlan copies them into your games folder and sorts them by console.", "Archivos de juegos, .zip o carpetas enteras. Overlan los copia a tu carpeta de juegos y los ordena por consola."),
    EmptyFolderHint => ("Already keep your games in a folder? Choose it and Overlan finds them.", "\u{bf}Ya tienes tus juegos en una carpeta? El\u{ed}gela y Overlan los encuentra."),
    EmptyConsoles => ("Consoles you can play", "Consolas que puedes jugar"),
    ChooseFiles => ("Choose files", "Elegir archivos"),
    AddGames => ("Add games", "Agregar juegos"),
    AddGamesTip => ("Copy games into your library. You can also drag them onto the window.", "Copia juegos a tu biblioteca. Tambi\u{e9}n puedes arrastrarlos a la ventana."),
    AddGameFiles => ("Game files\u{2026}", "Archivos de juegos\u{2026}"),
    AddGameFolder => ("Switch 2 folder\u{2026}", "Carpeta de Switch 2\u{2026}"),
    AddGameFolderDialog => ("Choose the game's folder. It stays where it is.", "Elige la carpeta del juego. Se queda donde est\u{e1}."),
    AddGamesDialog => ("Choose the games to add", "Elige los juegos que quieres agregar"),
    DefaultGamesFolder => ("Games", "Juegos"),
    ImportChecking => ("Looking at the files\u{2026}", "Revisando los archivos\u{2026}"),
    ImportCopying => ("Copying {game}", "Copiando {game}"),
    ImportCount => ("Game {i} of {n}", "Juego {i} de {n}"),
    ImportBytes => ("{done} of {total}", "{done} de {total}"),
    ImportQueued => ("Those files are added when the current copy ends.", "Esos archivos se agregan cuando termine la copia actual."),
    ImportAddedOne => ("{game} added to your library.", "{game} agregado a tu biblioteca."),
    ImportAddedMany => ("{n} games added: {games}.", "{n} juegos agregados: {games}."),
    ImportAndMore => ("{games} and {n} more", "{games} y {n} m\u{e1}s"),
    ImportDuplicates => ("Already in your library: {games}.", "Ya est\u{e1} en tu biblioteca: {games}."),
    ImportNothing => ("There were no games among those files.", "No hab\u{ed}a juegos entre esos archivos."),
    ImportFolderCreated => ("Your games are kept in {folder}.", "Tus juegos se guardan en {folder}."),
    ImportTitleAdded => ("{n} games added to your library", "{n} juegos agregados a tu biblioteca"),
    ImportTitleOne => ("1 game added to your library", "1 juego agregado a tu biblioteca"),
    ImportTitleNone => ("No games were added", "No se agreg\u{f3} ning\u{fa}n juego"),
    ImportCancelled => ("Copy cancelled. What finished copying stays in your library.", "Copia cancelada. Lo que termin\u{f3} de copiarse sigue en tu biblioteca."),
    ImportLeftOut => ("Left out", "No se agregaron"),
    ImportTitlesAdded => ("Switch title.keys added.", "title.keys de Switch a\u{f1}adido."),
    ReasonNotAGame => ("not a game of a console Overlan plays", "no es un juego de una consola que Overlan juegue"),
    ReasonLooseTrack => ("a disc track: drop its .cue file with it", "es una pista de disco: arrastra tambi\u{e9}n su archivo .cue"),
    ReasonMissingTrack => ("a track it lists is missing: drop its .bin files with it", "falta una pista de las que indica: arrastra tambi\u{e9}n sus archivos .bin"),
    ReasonArchiveNoGame => ("no game inside", "no tiene ning\u{fa}n juego dentro"),
    ReasonTitleKeysAlone => ("drop it together with prod.keys", "arr\u{e1}stralo junto con prod.keys"),
    ReasonUnreadable => ("could not be read", "no se pudo leer"),
    ReasonDuplicate => ("already in your library", "ya est\u{e1} en tu biblioteca"),
    ReasonCopyFailed => ("could not be copied: check there is free space on the disk", "no se pudo copiar: revisa que haya espacio libre en el disco"),
    ProblemDetails => ("Details", "Detalles"),
    ProblemOk => ("Got it", "Entendido"),
    FixInstall => ("Install", "Instalar"),
    FixRetry => ("Try again", "Volver a intentar"),
    FixImportBios => ("Import BIOS", "Importar BIOS"),
    FixAddGame => ("Add the game", "Agregar el juego"),
    FixCheckUpdates => ("Check for updates", "Buscar actualizaciones"),
    ProblemInstallTitle => ("{console} could not be installed", "No se pudo instalar {console}"),
    ProblemBiosTitle => ("The {console} BIOS is missing", "Falta la BIOS de {console}"),
    ProblemSwitchGameTitle => ("This Switch game cannot start", "Este juego de Switch no puede abrirse"),
    ProblemStartTitle => ("{game} could not start", "No se pudo abrir {game}"),
    ProblemStartText => ("Something stopped the game from opening. Try again; if it keeps happening, the details help find out why.", "Algo impidi\u{f3} que el juego se abriera. Vuelve a intentarlo; si sigue pasando, los detalles ayudan a saber por qu\u{e9}."),
    ProblemCrashTitle => ("{game} closed because of an error", "{game} se cerr\u{f3} por un error"),
    ProblemCrashText => ("The game file or the emulator failed. Try again; if it happens again, try another copy of the game.", "Fall\u{f3} el archivo del juego o el emulador. Vuelve a intentarlo; si vuelve a pasar, prueba con otra copia del juego."),
    ProblemUnpackTitle => ("{game} could not be unpacked", "No se pudo descomprimir {game}"),
    ProblemJoinTitle => ("You cannot join this game", "No puedes unirte a esta partida"),
    ProblemPlayerTitle => ("Overlan Play is missing", "Falta Overlan Play"),
    ProblemDifferentText => ("Your copy of the game is not the same as your friend's. Ask them for the very same file and drag it into the window.", "Tu copia del juego no es la misma que la de tu amigo. P\u{ed}dele exactamente el mismo archivo y arr\u{e1}stralo a la ventana."),
    InstallingThenPlay => ("Installing {console}\u{2026} The game opens when it is ready.", "Instalando {console}\u{2026} El juego se abre al terminar."),
    PlayWithFriends => ("Play with friends", "Jugar con amigos"),
    PlayTogetherNone => ("{console} games are played by one person at a time.", "Los juegos de {console} se juegan de a una persona."),

    // Chat
    NavMembers => ("Members", "Miembros"),
    NavChat => ("Chat", "Chat"),
    NavManage => ("Admin", "Administraci\u{f3}n"),
    NavSettings => ("Settings", "Ajustes"),
    ChatYou => ("You", "T\u{fa}"),
    ChatEmptyTitle => ("No messages yet", "A\u{fa}n no hay mensajes"),
    ChatEmptyText => (
        "Messages sent while you are online show up here.",
        "Aqu\u{ed} aparecen los mensajes enviados mientras est\u{e1}s conectado."
    ),
    ChatPlaceholder => ("Type a message", "Escribe un mensaje"),
    ChatOfflinePlaceholder => ("Connect to send messages", "Con\u{e9}ctate para escribir"),
    ChatSend => ("Send", "Enviar"),
    ChatEveryone => ("Everyone in the network reads this chat.", "Todos en la red leen este chat."),

    // Removed
    RemovedTitle => (
        "You were removed from the network",
        "Te han quitado de la red"
    ),
    RemovedBody => (
        "The network owner removed this device and its access no longer works. To play again, ask the owner for a new invite.",
        "El propietario de la red ha quitado este equipo y su acceso ya no es v\u{e1}lido. Para volver a jugar, p\u{ed}dele una invitaci\u{f3}n nueva."
    ),
    RemovedAction => ("Join another network", "Unirme a otra red"),

    // Owner tools
    InviteSection => ("Invite a friend", "Invitar a un amigo"),
    InviteLabelPlaceholder => ("Friend's name", "Nombre del amigo"),
    InviteCreate => ("Create invite", "Crear invitaci\u{f3}n"),
    InviteHint => (
        "Each code works once and expires after 7 days.",
        "Cada c\u{f3}digo sirve una sola vez y caduca a los 7 d\u{ed}as."
    ),
    InviteReady => ("Invite for {label}", "Invitaci\u{f3}n para {label}"),
    InviteCopyCode => ("Copy code", "Copiar c\u{f3}digo"),
    InviteCopyMessage => ("Copy message", "Copiar mensaje"),
    InviteMessage => (
        "I'm inviting you to our game network on Overlan.\n1. Install Overlan.\n2. Open it, enter your name and paste this code:\n{code}",
        "Te invito a nuestra red de juegos en Overlan.\n1. Instala Overlan.\n2. \u{c1}brelo, escribe tu nombre y pega este c\u{f3}digo:\n{code}"
    ),
    PendingSection => ("Pending invites", "Invitaciones pendientes"),
    PendingEmpty => ("No pending invites", "No hay invitaciones pendientes"),
    ExpiresIn => ("Expires in {span}", "Caduca en {span}"),
    RevokeTip => ("Revoke invite", "Revocar invitaci\u{f3}n"),
    RemoveTitle => ("Remove {name}?", "\u{bf}Quitar a {name}?"),
    RemoveText => (
        "They will be disconnected right away and lose access. You can invite them again with a new code.",
        "Se desconectar\u{e1} de inmediato y perder\u{e1} el acceso. Puedes volver a invitarle con un c\u{f3}digo nuevo."
    ),
    RemoveConfirm => ("Remove", "Quitar"),
    MemberRemoved => ("{name} was removed", "{name} ya no est\u{e1} en la red"),
    ServerSection => ("Server", "Servidor"),
    StatsUptime => ("Uptime", "Tiempo encendido"),
    StatsOnline => ("Members online", "Miembros en l\u{ed}nea"),
    StatsRelayed => ("Relayed traffic", "Tr\u{e1}fico retransmitido"),
    StatsRelayedTip => ("Traffic that went through the server.\n- Happens when two members **cannot connect directly**.\n> Less is better: it means direct routes work.", "Tr\u{e1}fico que pas\u{f3} por el servidor.\n- Ocurre cuando dos miembros **no pueden conectarse directamente**.\n> Cuanto menos, mejor: significa que las rutas directas funcionan."),
    NoData => ("No data yet", "Sin datos todav\u{ed}a"),
    MoveSection => ("Server address", "Direcci\u{f3}n del servidor"),
    MoveHint => (
        "Moved the server to another machine? Enter its new address (IP:port). Every member is told and reconnects there. Keep the old server running a few days so members who are offline now also get the notice.",
        "\u{bf}Mudaste el servidor a otra m\u{e1}quina? Escribe su nueva direcci\u{f3}n (IP:puerto). Todos los miembros reciben el aviso y se reconectan all\u{ed}. Deja el servidor anterior encendido unos d\u{ed}as para que tambi\u{e9}n se enteren quienes ahora est\u{e1}n desconectados."
    ),
    MovePlaceholder => ("New address, e.g. 203.0.113.10:443", "Nueva direcci\u{f3}n, p. ej. 203.0.113.10:443"),
    MoveAction => ("Announce", "Anunciar"),
    MoveInvalid => (
        "Use IP:port, separated by commas (up to 4).",
        "Usa IP:puerto, separadas por comas (hasta 4)."
    ),
    MoveConfirmTitle => ("Announce the new server address?", "\u{bf}Anunciar la nueva direcci\u{f3}n del servidor?"),
    MoveConfirmText => (
        "Every member will reconnect to {address}. Make sure the new server is already running there with a copy of this network.",
        "Todos los miembros se reconectar\u{e1}n a {address}. Aseg\u{fa}rate de que el nuevo servidor ya est\u{e9} funcionando all\u{ed} con una copia de esta red."
    ),
    MoveConfirm => ("Announce", "Anunciar"),
    MoveDone => ("New address announced", "Nueva direcci\u{f3}n anunciada"),

    // Settings
    SettingsProfile => ("Profile", "Perfil"),
    SettingsName => ("Name others see", "Nombre que ven los dem\u{e1}s"),
    SettingsNameSaved => ("Name saved", "Nombre guardado"),
    SettingsNetwork => ("Network", "Red"),
    SettingsRole => ("Your role", "Tu rol"),
    SettingsNetworkName => ("Network name", "Nombre de la red"),
    SettingsNetworkNameHint => (
        "Everyone in the network sees it, and new invites use it.",
        "Lo ven todos los miembros y aparece en las invitaciones nuevas."
    ),
    NetworkNameRule => (
        "Up to 32 letters. Accents and emoji take more room.",
        "Hasta 32 letras. Los acentos y los emoji ocupan m\u{e1}s."
    ),
    NetworkRenamed => ("Network renamed", "Red renombrada"),
    SettingsGeneral => ("General", "General"),
    SettingsTroubleshooting => ("Troubleshooting", "Soluci\u{f3}n de problemas"),
    RepairTitle => ("Repair network", "Reparar la red"),
    RepairText => (
        "Use this if games can't see each other. It reapplies the network settings on this computer.",
        "\u{da}salo si los juegos no se ven entre s\u{ed}. Vuelve a aplicar la configuraci\u{f3}n de red de este equipo."
    ),
    RepairButton => ("Repair", "Reparar"),
    RepairDone => ("Network repaired", "Red reparada"),
    LeaveTitle => ("Leave network", "Salir de la red"),
    LeaveButton => ("Leave network", "Salir de la red"),
    LeaveConfirmTitle => ("Leave the network?", "\u{bf}Salir de la red?"),
    LeaveConfirmText => (
        "This device will disconnect and forget {network}. To come back you will need a new invite.",
        "Este equipo se desconectar\u{e1} y olvidar\u{e1} {network}. Para volver necesitar\u{e1}s una invitaci\u{f3}n nueva."
    ),
    LeaveConfirm => ("Leave", "Salir"),
    UpdatesSection => ("Updates", "Actualizaciones"),
    UpdatesChannel => ("Update channel", "Canal de actualizaciones"),
    ChannelStable => ("Stable", "Estable"),
    ChannelHelp => (
        "Nightly installs experimental builds automatically. Switching back requires a newer Stable release.",
        "Nightly instala versiones experimentales automáticamente. Para volver se necesita una versión estable más reciente."
    ),
    ChannelPending => ("Changing channel…", "Cambiando de canal…"),
    ChannelFailed => ("Could not change the update channel.", "No se pudo cambiar el canal de actualizaciones."),
    UpdatesVersion => ("Installed version", "Versi\u{f3}n instalada"),
    UpdatesAutomatic => (
        "Overlan looks for updates by itself and installs them when nobody is playing.",
        "Overlan busca actualizaciones solo y las instala cuando nadie est\u{e1} jugando."
    ),
    UpdatesManual => (
        "On Linux, update Overlan from a terminal: sudo overlan-linux update",
        "En Linux, actualiza Overlan desde una terminal: sudo overlan-linux update"
    ),
    UpdatesDownloading => (
        "Downloading Overlan {version}\u{2026}",
        "Descargando Overlan {version}\u{2026}"
    ),
    UpdatesReady => (
        "Overlan {version} is ready to install.",
        "Overlan {version} est\u{e1} listo para instalar."
    ),
    UpdatesCheck => ("Check for updates", "Buscar actualizaciones"),
    UpdatesUpToDate => ("Overlan is up to date", "Overlan est\u{e1} al d\u{ed}a"),
    UpdatesFound => (
        "Overlan {version} found. It downloads in the background.",
        "Overlan {version} encontrado. Se descarga en segundo plano."
    ),
    UpdateReadyTitle => ("Overlan {version} is ready.", "Overlan {version} est\u{e1} listo."),
    UpdateReadyText => (
        "Updating restarts the app. Your connection drops for a few seconds.",
        "Actualizar reinicia la app. Tu conexi\u{f3}n se corta unos segundos."
    ),
    UpdateNow => ("Update now", "Actualizar ahora"),
    UpdateLater => ("Later", "M\u{e1}s tarde"),
    UpdateStarting => (
        "Updating\u{2026} the app will reopen in a moment.",
        "Actualizando\u{2026} la app se abrir\u{e1} de nuevo en un momento."
    ),
    AboutSection => ("About", "Acerca de"),
    AboutApp => ("App version", "Versi\u{f3}n de la app"),
    AboutService => ("Service version", "Versi\u{f3}n del servicio"),

    // Failures
    FailInvalidCode => (
        "That invite code isn't valid. Check that you pasted all of it.",
        "Ese c\u{f3}digo de invitaci\u{f3}n no es v\u{e1}lido. Comprueba que lo pegaste completo."
    ),
    FailCodeRejected => (
        "The server rejected this code. It may have been used already, expired or revoked. Ask the owner for a new one.",
        "El servidor rechaz\u{f3} este c\u{f3}digo. Puede que ya se haya usado, haya caducado o lo hayan revocado. Pide uno nuevo al propietario."
    ),
    FailUnreachable => (
        "Can't reach the server. Check your internet connection.",
        "No se puede llegar al servidor. Revisa tu conexi\u{f3}n a internet."
    ),
    FailNotJoined => (
        "This device isn't part of a network yet.",
        "Este equipo todav\u{ed}a no forma parte de ninguna red."
    ),
    FailOffline => (
        "You're not connected. Open the menu with your network's name and choose Connect.",
        "No est\u{e1}s conectado. Abre el men\u{fa} con el nombre de tu red y elige Conectar."
    ),
    FailForbidden => (
        "Only the network owner can do that.",
        "Solo el propietario de la red puede hacer eso."
    ),
    FailNotFound => (
        "That no longer exists. Refresh and try again.",
        "Eso ya no existe. Actualiza e int\u{e9}ntalo de nuevo."
    ),
    FailInvalidInput => (
        "Some of the information isn't valid. Check it and try again.",
        "Alg\u{fa}n dato no es v\u{e1}lido. Rev\u{ed}salo e int\u{e9}ntalo de nuevo."
    ),
    FailAdapterFailed => (
        "The virtual network adapter couldn't be started. Try Repair network in Settings, or restart your computer.",
        "No se pudo iniciar el adaptador de red virtual. Prueba \u{ab}Reparar la red\u{bb} en Ajustes o reinicia el equipo."
    ),
    FailUpdateCheck => (
        "Couldn't check for updates. Check your internet connection and try again.",
        "No se pudo buscar actualizaciones. Revisa tu conexi\u{f3}n a internet e int\u{e9}ntalo de nuevo."
    ),
    FailNoUpdate => (
        "There is no update to install.",
        "No hay ninguna actualizaci\u{f3}n para instalar."
    ),
    FailUpdateFailed => (
        "The update couldn't be started. Try again in a moment.",
        "No se pudo iniciar la actualizaci\u{f3}n. Int\u{e9}ntalo de nuevo en un momento."
    ),
    FailBusy => (
        "Overlan is busy right now. Try again in a moment.",
        "Overlan est\u{e1} ocupado ahora mismo. Int\u{e9}ntalo de nuevo en un momento."
    ),
    FailInternal => (
        "Something went wrong inside Overlan. Try again.",
        "Algo fall\u{f3} dentro de Overlan. Int\u{e9}ntalo de nuevo."
    ),

    // Redesign
    NavLibrary => ("Library", "Biblioteca"),
    SearchPlaceholder => ("Search", "Buscar"),
    SidebarPingTip => ("The state of this PC in your network.\n+ The number is your **ping to the Overlan server**.\n> Under 70 ms is great for playing.\n> Click for: connect or disconnect, copy your IP, repair.", "El estado de este equipo en tu red.\n+ El n\u{fa}mero es tu **ping al servidor de Overlan**.\n> Menos de 70 ms es ideal para jugar.\n> Haz clic para: conectar o desconectar, copiar tu IP, reparar."),
    ThisDevice => ("This PC", "Este equipo"),
    MenuDetails => ("View details", "Ver detalles"),
    MenuMore => ("More actions", "M\u{e1}s acciones"),
    MenuMention => ("Mention in the chat", "Mencionar en el chat"),
    MenuRemove => ("Remove from the network", "Quitar de la red"),
    MenuReveal => ("Show in folder", "Mostrar en la carpeta"),
    MenuInstallConsole => ("Install {console}", "Instalar {console}"),
    MenuCopyMyAddress => ("Copy my address", "Copiar mi direcci\u{f3}n"),
    MenuNetworkSettings => ("Network settings", "Ajustes de la red"),
    MenuEffects => ("Effects", "Efectos"),
    ColumnName => ("Name", "Nombre"),
    ColumnActivity => ("Activity", "Actividad"),
    ColumnPing => ("Ping", "Ping"),
    ColumnRoute => ("Route", "Ruta"),
    RouteServer => ("Server", "Servidor"),
    RouteHelp => ("How your data reaches this person.\n+ **Direct**: from PC to PC, the fastest.\n- **Server**: through the Overlan server, when a router blocks the direct one.\n- **Shortcut**: through another member who reaches them faster.\n> All of them work for playing.", "C\u{f3}mo llegan tus datos a esta persona.\n+ **Directa**: de PC a PC, lo m\u{e1}s r\u{e1}pido.\n- **Servidor**: a trav\u{e9}s del servidor de Overlan, cuando un router bloquea la directa.\n- **Atajo**: a trav\u{e9}s de otro miembro que llega antes.\n> Todas sirven para jugar."),
    InviteAction => ("Invite", "Invitar"),
    HostingShareShort => ("Friends connect to", "Tus amigos se conectan a"),
    PropAddress => ("Network IP", "IP en la red"),
    PropAddressHelp => ("The address of this PC inside your Overlan network.\n+ Games played over **LAN** use it to find each other.\n> Share it when a game asks for the host's IP.", "La direcci\u{f3}n de este equipo dentro de tu red de Overlan.\n+ Los juegos en **red local (LAN)** la usan para encontrarse.\n> Comp\u{e1}rtela cuando un juego pida la IP del anfitri\u{f3}n."),
    PropStability => ("Stability", "Estabilidad"),
    PropStabilityHelp => ("Whether the connection is steady.\n+ **Excellent**: no packets lost, ping barely changes.\n- **Good**: small variations, hard to notice.\n! **Unstable**: stutters in games, even with a low ping.", "Si la conexi\u{f3}n es constante.\n+ **Excelente**: sin paquetes perdidos y el ping casi no cambia.\n- **Buena**: peque\u{f1}as variaciones, dif\u{ed}ciles de notar.\n! **Inestable**: tirones en los juegos, aunque el ping sea bajo."),
    StabilityExcellent => ("Excellent", "Excelente"),
    StabilityGood => ("Good", "Buena"),
    StabilityPoor => ("Unstable", "Inestable"),
    DetailsTechnical => ("Technical details", "Detalles t\u{e9}cnicos"),
    RouterHelp => ("How strict the router is with incoming connections.\n+ **Normal**: Overlan can open a direct route.\n! **Strict**: common on mobile data and some providers; traffic goes through the server.\n> Both work for playing.", "Qu\u{e9} tan estricto es el router con las conexiones entrantes.\n+ **Normal**: Overlan puede abrir una ruta directa.\n! **Estricto**: com\u{fa}n en datos m\u{f3}viles y algunos proveedores; el tr\u{e1}fico pasa por el servidor.\n> Los dos sirven para jugar."),
    JitterHelp => ("How much the ping changes from one moment to the next.\n+ **Under 10 ms**: smooth.\n! **Higher**: feels like stutters.", "Cu\u{e1}nto cambia el ping de un momento a otro.\n+ **Menos de 10 ms**: fluido.\n! **M\u{e1}s**: se nota como tirones."),
    NextSwitchHelp => ("Overlan waits a little before changing routes again.\n+ So the connection **does not jump** back and forth.", "Overlan espera un poco antes de volver a cambiar de ruta.\n+ As\u{ed} la conexi\u{f3}n **no salta** de un lado a otro."),
    LibraryNoMatchTitle => ("No games match", "Ning\u{fa}n juego coincide"),
    LibraryNoMatchText => ("Try another name or show every console.", "Prueba con otro nombre o muestra todas las consolas."),
    FilterConsole => ("Console", "Consola"),
    FilterAll => ("All", "Todas"),
    FilterOrder => ("Order", "Orden"),
    SortName => ("Name", "Nombre"),
    SortConsole => ("Console", "Consola"),
    SortPlayers => ("Most players", "M\u{e1}s jugadores"),
    GameHowToPlay => ("How to play", "C\u{f3}mo jugar"),
    GameNeedsConsole => ("{console} is not installed yet", "{console} a\u{fa}n no est\u{e1} instalada"),
    PlayCreate => ("Create a game", "Crear partida"),
    WayShareButton => ("Share", "Compartir"),
    WaySoloButton => ("Play", "Jugar"),
    Recommended => ("Recommended", "Recomendado"),
    PropConsole => ("Console", "Consola"),
    PropPlayers => ("Players", "Jugadores"),
    PlayersUpTo => ("Up to {n}", "Hasta {n}"),
    PropOnline => ("Online play", "Juego en l\u{ed}nea"),
    PropEmulator => ("Emulator", "Emulador"),
    PropStatus => ("Status", "Estado"),
    PropFile => ("File", "Archivo"),
    PropSize => ("Size", "Tama\u{f1}o"),
    PropArchive => ("Archive", "Comprimido"),
    PropArchiveHelp => ("The game is inside a .zip or .7z file.\n+ It is unpacked **once**, the first time you play.\n+ Your file is **not touched**.", "El juego est\u{e1} dentro de un archivo .zip o .7z.\n+ Se descomprime **una sola vez**, la primera vez que juegas.\n+ Tu archivo **no se toca**."),
    ArchivePacked => ("Unpacked the first time", "Se descomprime la primera vez"),
    ArchiveUnpacked => ("Ready", "Listo"),
    StatusReady => ("Ready to play", "Listo para jugar"),
    StatusNotInstalled => ("Console not installed", "Consola sin instalar"),
    StatusNeedsBios => ("Needs the BIOS", "Falta la BIOS"),
    ModeRollback => ("Each on their own PC", "Cada uno en su PC"),
    ModeRollbackHelp => ("Every player runs the game on their own PC.\n+ Only the **buttons** travel: it feels like the same room.\n+ Overlan hides small delays by itself (**rollback**).\n! Each friend needs **their own copy** of the game.", "Cada jugador ejecuta el juego en su propia PC.\n+ Solo viajan los **botones**: se siente como estar en la misma sala.\n+ Overlan oculta solo los peque\u{f1}os retrasos (**rollback**).\n! Cada amigo necesita **su propia copia** del juego."),
    ModeShare => ("Shared screen", "Pantalla compartida"),
    ModeShareHelp => ("Only your PC runs the game; friends see your screen.\n+ Friends **do not need the game**.\n+ Each one plays with **their own controller**.\n> Used for consoles that cannot be kept exactly in step on several PCs.", "Solo tu PC ejecuta el juego; tus amigos ven tu pantalla.\n+ Tus amigos **no necesitan el juego**.\n+ Cada uno juega con **su propio mando**.\n> Se usa en consolas que no se pueden sincronizar con exactitud entre varias PCs."),
    ModeLink => ("Link cable", "Cable link"),
    ModeLinkHelp => ("Every player has their own Game Boy Advance, linked by an emulated cable.\n+ **Multiplayer, trades and battles**.\n+ Each player keeps **their own save**.\n! Each friend needs **their own copy** of the game.", "Cada jugador tiene su propia Game Boy Advance, unidas por un cable emulado.\n+ **Multijugador, intercambios y combates**.\n+ Cada jugador conserva **su propia partida guardada**.\n! Cada amigo necesita **su propia copia** del juego."),
    ModeDsWireless => ("Local wireless", "Inal\u{e1}mbrico local"),
    ModeDsWirelessHelp => ("Two to four players, each with their own Nintendo DS, joined as if they were in the same room.\n+ Use the game's **DS Wireless Play** menu.\n+ Each player keeps **their own save**.\n+ Smooth **over the internet**: every console runs on every PC and only buttons and touches travel. With a high ping the controls respond a little later (about 0.1 s at 150 ms of ping).\n! Each friend needs **their own copy** of the game.", "De dos a cuatro jugadores, cada uno con su Nintendo DS, unidas como si estuvieran en la misma sala.\n+ Usa el men\u{fa} **Juego inal\u{e1}mbrico DS** del juego.\n+ Cada jugador conserva **su propia partida guardada**.\n+ Fluido **por internet**: todas las consolas corren en cada PC y solo viajan los botones y los toques. Con mucho ping los controles responden un poco despu\u{e9}s (unos 0,1 s con 150 ms de ping).\n! Cada amigo necesita **su propia copia** del juego."),
    ModeAlone => ("One player", "Un jugador"),
    ModeAloneHelp => ("This console's games are played alone for now.\n> Online play for it is on the way.", "Por ahora los juegos de esta consola se juegan solo.\n> El juego en l\u{ed}nea para ella est\u{e1} en camino."),
    ChatWhoReads => ("{n} online now", "{n} en l\u{ed}nea ahora"),
    ChatHint => ("Enter sends. Right-click a message to copy it.", "Enter env\u{ed}a. Clic derecho en un mensaje para copiarlo."),
    AdminInvites => ("Invites", "Invitaciones"),
    AdminInvitesText => ("Create a code for each person who should join the network.", "Crea un c\u{f3}digo para cada persona que deba unirse a la red."),
    PendingEmptyText => ("Codes nobody has used yet show up here.", "Aqu\u{ed} aparecen los c\u{f3}digos que nadie ha usado todav\u{ed}a."),
    AdminMembersText => ("Everyone in the network. Removing someone disconnects them; they need a new invite to come back.", "Todas las personas de la red. Quitar a alguien lo desconecta; necesitar\u{e1} una invitaci\u{f3}n nueva para volver."),
    AdminNoMembers => ("Nobody else yet", "Todav\u{ed}a no hay nadie m\u{e1}s"),
    AdminNoMembersText => ("Create an invite and send it to a friend.", "Crea una invitaci\u{f3}n y env\u{ed}asela a un amigo."),
    AdminServer => ("Server", "Servidor"),
    AdminServerText => ("The machine that connects everyone. It only carries traffic when two members cannot reach each other directly.", "La m\u{e1}quina que conecta a todos. Solo lleva tr\u{e1}fico cuando dos miembros no pueden conectarse directamente."),
    StatsUptimeHelp => ("Time since the server last started.", "Tiempo desde que el servidor arranc\u{f3} por \u{fa}ltima vez."),
    AdvancedZone => ("Advanced", "Avanzado"),
    MoveExplain => ("Only when the server moved to another machine or address. A wrong address disconnects everyone.", "Solo si el servidor cambi\u{f3} de m\u{e1}quina o de direcci\u{f3}n. Una direcci\u{f3}n equivocada desconecta a todos."),
    SettingsGroupAccount => ("Account", "Cuenta"),
    SettingsGroupApp => ("App", "Aplicaci\u{f3}n"),
    SettingsGroupSupport => ("Support", "Soporte"),
    SettingsProfileText => ("How the others see you in the network.", "C\u{f3}mo te ven los dem\u{e1}s en la red."),
    SettingsNameHelp => ("Shown in the member list, the chat and your games.", "Aparece en la lista de miembros, el chat y tus partidas."),
    RoleOwnerHelp => ("You created the network: you invite and remove members and manage the server.", "Creaste la red: invitas y quitas miembros y administras el servidor."),
    RoleMemberHelp => ("You were invited. The owner manages the network.", "Te invitaron. El propietario administra la red."),
    SettingsNetworkText => ("The network this PC is in, and what to do when something fails.", "La red en la que est\u{e1} este equipo, y qu\u{e9} hacer si algo falla."),
    SettingsNetworkNameOwnerOnly => ("Only the owner can rename the network.", "Solo el propietario puede cambiar el nombre de la red."),
    DangerZone => ("Danger zone", "Zona de riesgo"),
    SettingsGeneralText => ("Language and how much detail the app shows.", "Idioma y cu\u{e1}nto detalle muestra la aplicaci\u{f3}n."),
    LanguageHelp => ("The language of the whole app.", "El idioma de toda la aplicaci\u{f3}n."),
    SettingsGames => ("Games", "Juegos"),
    SettingsGamesText => ("Where your games are and how they play.", "D\u{f3}nde est\u{e1}n tus juegos y c\u{f3}mo se juegan."),
    CoversTitle => ("Covers", "Portadas"),
    CoversText => ("Downloads each game's cover once from the open libretro collection, or from Wikipedia for Switch games without an icon. Only the game's name is sent.", "Descarga una vez la portada de cada juego de la colecci\u{f3}n abierta de libretro, o de Wikipedia para los juegos de Switch sin icono. Solo se env\u{ed}a el nombre del juego."),
    SettingsInGame => ("During the game", "Durante la partida"),
    VolumeTitle => ("Volume", "Volumen"),
    VolumeText => ("For every console. It can also be changed in the game menu (Esc).", "Para todas las consolas. Tambi\u{e9}n se cambia en el men\u{fa} del juego (Esc)."),
    MuteTitle => ("Mute", "Silenciar"),
    MuteText => ("Games start without sound.", "Los juegos empiezan sin sonido."),
    QualityTitle => ("Shared screen quality", "Calidad de la pantalla compartida"),
    QualityText => ("Automatic adapts to each friend's connection. Low uses less data and 30 pictures a second.", "Autom\u{e1}tica se adapta a la conexi\u{f3}n de cada amigo. Baja usa menos datos y 30 im\u{e1}genes por segundo."),
    QualityAuto => ("Automatic", "Autom\u{e1}tica"),
    QualityHigh => ("High", "Alta"),
    QualityMedium => ("Medium", "Media"),
    QualityLow => ("Low", "Baja"),
    FilterTitle => ("Picture filter", "Filtro de imagen"),
    FilterViewerText => ("What you see when a friend shares their screen. All filters are also in the game menu (Esc) and only change your own screen.", "Lo que ves cuando un amigo comparte su pantalla. Todos los filtros tambi\u{e9}n est\u{e1}n en el men\u{fa} del juego (Esc) y solo cambian tu pantalla."),
    FilterViewer => ("Shared screen", "Pantalla compartida"),
    FilterOriginal => ("Original", "Original"),
    FilterSmooth => ("Smooth", "Suave"),
    FilterCrt => ("CRT", "CRT"),
    FilterLcd => ("LCD grid", "Rejilla LCD"),
    ShowPlayersTitle => ("Show players and ping", "Mostrar jugadores y ping"),
    ShowPlayersText => ("A small panel in a corner of the game with who is playing and their ping.", "Un panel peque\u{f1}o en una esquina del juego con qui\u{e9}n juega y su ping."),
    ConsoleInstalled => ("Installed", "Instalada"),
    BiosMissingShort => ("BIOS missing", "Falta la BIOS"),
    UpdatesPageText => ("Overlan keeps itself up to date.", "Overlan se mantiene actualizado solo."),
    UpdatesVersionHelp => ("The version of this app.", "La versi\u{f3}n de esta aplicaci\u{f3}n."),
    UpdatesStatus => ("Status", "Estado"),
    DiagnosticsPageText => ("Tools for when something does not work.", "Herramientas para cuando algo no funciona."),
    AboutText => ("Versions and the open source projects Overlan is built on.", "Versiones y los proyectos de c\u{f3}digo abierto sobre los que est\u{e1} hecho Overlan."),
    AboutServiceHelp => ("The background service that runs the network on this PC.", "El servicio en segundo plano que mantiene la red en este equipo."),
    CreditsTitle => ("Open source", "C\u{f3}digo abierto"),
    CreditsPlayLine => ("The game player of Overlan", "El reproductor de juegos de Overlan"),
    CreditsMgba => ("The linked Game Boy Advances", "Las Game Boy Advance enlazadas"),
    CreditsFonts => ("Fonts", "Tipograf\u{ed}as"),
    CreditsIcons => ("Icons", "Iconos"),
    CreditsArtCnn => ("Neural network that enlarges a friend's game", "Red neuronal que ampl\u{ed}a el juego de un amigo"),
    CreditsFsr => ("Edge-directed scaling of a friend's game", "Escalado por bordes del juego de un amigo"),
    CreditsCovers => ("Game covers, downloaded when enabled", "Portadas de los juegos, descargadas si est\u{e1}n activadas"),
    PalettePlaceholder => ("Search games, members, settings\u{2026}", "Busca juegos, miembros, ajustes\u{2026}"),
    PaletteGames => ("Games", "Juegos"),
    PaletteGo => ("Go to", "Ir a"),
    PaletteGoTo => ("Page", "P\u{e1}gina"),
    PaletteActions => ("Actions", "Acciones"),
    PaletteNothing => ("Nothing found.", "No se encontr\u{f3} nada."),
    PaletteMove => ("move", "moverse"),
    PaletteOpen => ("open", "abrir"),
    PaletteClose => ("close", "cerrar"),
    // Vercel-style redesign
    MembersSummary => ("{online} online of {total}", "{online} en l\u{ed}nea de {total}"),
    YourConnection => ("Your connection", "Tu conexi\u{f3}n"),
    MembersTitle => ("People in the network", "Personas en la red"),
    AppUnknown => ("Unknown", "Desconocida"),
    HowYouConnect => ("How you connect", "C\u{f3}mo se conectan"),
    MemberOfflineTitle => ("Offline right now", "Desconectado ahora"),
    MemberOfflineText => ("Their connection details show up as soon as they open Overlan.", "Los datos de su conexi\u{f3}n aparecen en cuanto abra Overlan."),
    SidebarNetworkTitle => ("Your network", "Tu red"),
    SearchTip => ("Find games, members, settings and actions (Ctrl K)", "Busca juegos, miembros, ajustes y acciones (Ctrl K)"),
    PlayingNow => ("Playing {game}", "Jugando {game}"),
    HostingPlayers => ("In this game: {players}", "En esta partida: {players}"),
    PlayerNumber => ("Player {n}", "Jugador {n}"),
    PlayerOnScreen => ("{name} (screen)", "{name} (pantalla)"),
    JoinChoiceTitle => ("Join {game}", "Unirte a {game}"),
    JoinChoiceText => ("Choose how you want to play.", "Elige c\u{f3}mo quieres jugar."),
    JoinScreenTitle => ("Play watching the host's screen", "Jugar viendo la pantalla del anfitri\u{f3}n"),
    JoinScreenText => ("The game runs on your friend's PC: you see its screen and play with your own controller. You do not need the game.", "El juego corre en la PC de tu amigo: ves su pantalla y juegas con tu propio mando. No necesitas el juego."),
    JoinScreenButton => ("Watch and play", "Ver y jugar"),
    JoinCopyTitle => ("Play with your own copy", "Jugar con tu propia copia"),
    JoinCopyText => ("The game runs on your PC, so the controls answer sooner.", "El juego corre en tu PC, as\u{ed} que los controles responden m\u{e1}s r\u{e1}pido."),
    JoinRyubingTitle => ("Play with your own Ryubing (local wireless)", "Jugar con tu propio Ryubing (inal\u{e1}mbrico local)"),
    JoinRyubingText => ("Open the game in your Ryubing and enter its local wireless mode: you find your friend as in the same room.", "Abre el juego en tu Ryubing y entra a su modo inal\u{e1}mbrico local: se encuentran como en la misma sala."),
    JoinNoCopy => ("You do not have this game: {game}", "No tienes este juego: {game}"),
    JoinFriendOld => ("Your friend needs to update Overlan", "Tu amigo necesita actualizar Overlan"),
    JoinEachPc => ("This console plays on each PC", "Esta consola se juega en cada PC"),
    PlayTogetherSwitch => ("Up to {n} players. Friends join with their own Ryubing and their own copy of the game, in its local wireless mode, or play watching your screen with their own controller and no game at all.", "Hasta {n} jugadores. Tus amigos se unen con su propio Ryubing y su copia del juego, en su modo inal\u{e1}mbrico local, o juegan viendo tu pantalla con su propio mando, sin necesitar el juego."),
    LibrarySummary => ("{n} games, {ready} ready to play", "{n} juegos, {ready} listos para jugar"),
    ViewRows => ("Compact rows", "Filas compactas"),
    ViewList => ("List with details", "Lista con detalles"),
    ViewCards => ("Cards with covers", "Tarjetas con portada"),
    RoomLive => ("Open", "Abierta"),
    PlayersUpToLong => ("Up to {n} players", "Hasta {n} jugadores"),
    SettingsLead => ("Your profile, the network, the app and your games.", "Tu perfil, la red, la aplicaci\u{f3}n y tus juegos."),
    PropAddressShort => ("The address of this PC in the network. LAN games use it to find each other.", "La direcci\u{f3}n de este equipo en la red. Los juegos en red local la usan para encontrarse."),
    ModeLan => ("Local network", "Red local"),
    ModeLanHelp => ("Each player opens the game on their own PC.\n+ The game finds the others **as on one local network**: use its **local wireless** play.\n+ Works with every game that has it (Mario Kart 8 Deluxe, Smash, Splatoon\u{2026}).\n! Each friend needs **their own copy** of the game and Switch set up.", "Cada jugador abre el juego en su PC.\n+ El juego encuentra a los dem\u{e1}s **como en una red local**: usa su modo **inal\u{e1}mbrico local**.\n+ Funciona con cualquier juego que lo tenga (Mario Kart 8 Deluxe, Smash, Splatoon\u{2026}).\n! Cada amigo necesita **su propia copia** del juego y Switch configurado."),
    WayLocalWireless => ("Local wireless play", "Juego local inal\u{e1}mbrico"),
    PlayTogetherLan => ("Up to {n} consoles. Each friend opens the same game on their PC with Overlan and everyone enters the game's local wireless mode: you find each other as in the same room.", "Hasta {n} consolas. Cada amigo abre el mismo juego en su PC con Overlan y todos entran al modo inal\u{e1}mbrico local del juego: se encuentran como en la misma sala."),
    ModeAdhoc => ("Ad hoc wireless", "Inal\u{e1}mbrico Ad Hoc"),
    ModeAdhocHelp => ("Each player runs the game on their own PC.\n+ The PSP's **Ad Hoc** play works over Overlan, as if you were in the same room.\n+ The game's host runs the **ad hoc server** for everyone: nothing to set up, and it only uses the Overlan network.\n+ Each player keeps **their own save**.\n! Each friend needs **their own copy** of the game.", "Cada jugador ejecuta el juego en su propia PC.\n+ El modo **Ad Hoc** de la PSP funciona por Overlan, como si estuvieran en la misma sala.\n+ El anfitri\u{f3}n de la partida ejecuta el **servidor ad hoc** para todos: no hay nada que configurar y solo usa la red de Overlan.\n+ Cada jugador conserva **su propia partida guardada**.\n! Cada amigo necesita **su propia copia** del juego."),
    PlayTogetherAdhoc => ("Up to {n} players. Create the game, your friends join from Overlan, and everyone picks the game's **Ad Hoc** mode: you find each other as on real PSPs.", "Hasta {n} jugadores. Crea la partida, tus amigos se unen desde Overlan y todos eligen el modo **Ad Hoc** del juego: se encuentran como en una PSP de verdad."),
    StatusNeedsSwitchFiles => ("Needs setting up", "Falta configurar"),
    StatusNeedsNewerKeys => ("Needs newer keys", "Faltan claves m\u{e1}s nuevas"),
    SwitchSetUp => ("Set up Switch", "Configurar Switch"),
    SwitchSetUpShort => ("Set up", "Configurar"),
    SwitchNeededTitle => ("Switch needs your keys and firmware", "Switch necesita tus claves y firmware"),
    SwitchNeededText => ("They are files from your own console: prod.keys (with title.keys) and the firmware as a .zip. Overlan looks for them in your games folder and asks for them if they are not there. They stay on this PC only.", "Son archivos de tu propia consola: prod.keys (con title.keys) y el firmware en .zip. Overlan los busca en tu carpeta de juegos y te los pide si no est\u{e1}n. Se quedan solo en esta PC."),
    SwitchNewerTitle => ("Your keys are older than the firmware", "Tus claves son m\u{e1}s antiguas que el firmware"),
    SwitchNewerText => ("This firmware needs newer keys. Dump prod.keys again from your Switch with a Lockpick_RCM that supports its system version, put it in your games folder and press Set up.", "Este firmware necesita claves m\u{e1}s nuevas. Vuelve a sacar prod.keys de tu Switch con un Lockpick_RCM compatible con su versi\u{f3}n de sistema, ponlo en tu carpeta de juegos y pulsa Configurar."),
    SwitchReady => ("Ready \u{b7} firmware {version}", "Lista \u{b7} firmware {version}"),
    SwitchReadyPlain => ("Ready", "Lista"),
    SwitchMissingShort => ("Keys or firmware missing", "Faltan claves o firmware"),
    SwitchPickKeys => ("The prod.keys of your Switch", "El prod.keys de tu Switch"),
    SwitchPickFirmware => ("The firmware of your Switch (.zip)", "El firmware de tu Switch (.zip)"),
    SwitchSetUpDone => ("Switch is ready: firmware {version}.", "Switch est\u{e1} lista: firmware {version}."),
    SwitchSetUpDonePlain => ("Switch is ready.", "Switch est\u{e1} lista."),
    SwitchNotKeys => ("That file is not a Switch prod.keys.", "Ese archivo no es un prod.keys de Switch."),
    SwitchNotFirmware => ("That file is not a Switch firmware.", "Ese archivo no es un firmware de Switch."),
    SwitchKeysTooOld => ("Your keys cannot open this firmware: it needs newer ones (generation {needed}; yours go up to {have}). Dump them again from your Switch with an up-to-date Lockpick_RCM, or use an older firmware from your console.", "Tus claves no abren este firmware: necesita unas m\u{e1}s nuevas (generaci\u{f3}n {needed}; las tuyas llegan a la {have}). S\u{e1}calas de nuevo de tu Switch con un Lockpick_RCM actualizado, o usa un firmware m\u{e1}s antiguo de tu consola."),
    SwitchWrongKeys => ("Your keys do not open this firmware. Check they come from your own Switch.", "Tus claves no abren este firmware. Revisa que sean de tu propia Switch."),
    SwitchGameKeysTooOld => ("This game needs newer keys than yours. Dump them again from your Switch.", "Este juego necesita claves m\u{e1}s nuevas que las tuyas. S\u{e1}calas de nuevo de tu Switch."),
    SwitchGameUnreadable => ("Your keys do not open this game, or its file is damaged.", "Tus claves no abren este juego, o su archivo est\u{e1} da\u{f1}ado."),
    SwitchUpdateKeysTooOld => ("This game's update needs newer keys than yours. Dump them again from your Switch, or take the update out of your games folder.", "La actualizaci\u{f3}n de este juego necesita claves m\u{e1}s nuevas que las tuyas. S\u{e1}calas de nuevo de tu Switch o quita la actualizaci\u{f3}n de tu carpeta de juegos."),
    EmulatorPickHelp => ("Which emulator opens this game; Overlan remembers it.\n+ **Ryubing** also lets friends join with their own copy, over local wireless.\n+ **Lichii** is newer: try it when a game has problems in Ryubing. It is experimental.\n! Each one keeps **its own saves**.", "Qu\u{e9} emulador abre este juego; Overlan lo recuerda.\n+ Con **Ryubing** tus amigos tambi\u{e9}n pueden unirse con su propia copia, por inal\u{e1}mbrico local.\n+ **Lichii** es m\u{e1}s nuevo: pru\u{e9}balo si un juego falla en Ryubing. Es experimental.\n! Cada uno guarda **sus propias partidas**."),
    Switch2Experimental => ("Switch 2 support is experimental: some games do not start yet, or run slowly. Lichii, its emulator, needs a recent graphics card and at least 16 GB of memory.", "La compatibilidad con Switch 2 es experimental: algunos juegos a\u{fa}n no abren o van lentos. Lichii, su emulador, necesita una tarjeta gr\u{e1}fica reciente y al menos 16 GB de memoria."),
    LichiiExperimental => ("Lichii is experimental and needs a recent graphics card. If the game has problems, go back to Ryubing.", "Lichii es experimental y necesita una tarjeta gr\u{e1}fica reciente. Si el juego tiene problemas, vuelve a Ryubing."),
    LichiiRuntimeTitle => ("Lichii needs Microsoft's Visual C++ libraries", "Lichii necesita las bibliotecas Visual C++ de Microsoft"),
    LichiiRuntimeText => ("This PC does not have them. Lichii brings Microsoft's installer: Windows asks for your permission, and it takes less than a minute. Then open the game again.", "Esta PC no las tiene. Lichii trae el instalador de Microsoft: Windows te pide permiso y tarda menos de un minuto. Despu\u{e9}s vuelve a abrir el juego."),
    LichiiRuntimeRunning => ("Installing. Open the game again when it finishes.", "Instalando. Vuelve a abrir el juego cuando termine."),
    LichiiRuntimeFailed => ("The installer could not be opened.", "No se pudo abrir el instalador."),
    ExtrasTitle => ("Updates and DLC", "Actualizaciones y DLC"),
    ExtrasNone => ("No updates or DLC", "Sin actualizaciones ni DLC"),
    ExtrasHowTo => ("Put the update and DLC files (.nsp) in your games folder: Overlan finds them and loads them with the game.", "Pon los archivos de actualizaci\u{f3}n y DLC (.nsp) en tu carpeta de juegos: Overlan los encuentra y los carga con el juego."),
    ExtrasVersion => ("Version {version}", "Versi\u{f3}n {version}"),
    ExtrasOriginal => ("Original version", "Versi\u{f3}n original"),
    ExtrasUpdated => ("Update loaded", "Actualizaci\u{f3}n cargada"),
    ExtrasNotUpdated => ("No update", "Sin actualizaci\u{f3}n"),
    ExtrasDlcOn => ("{on} of {n} DLC on", "{on} de {n} DLC activados"),
    ExtrasNoDlc => ("No DLC", "Sin DLC"),
    ExtrasShow => ("Show", "Ver"),
    ExtrasHide => ("Hide", "Ocultar"),
    ExtrasUpdateRow => ("Update {version}", "Actualizaci\u{f3}n {version}"),
    ExtrasInUse => ("In use", "En uso"),
    ExtrasUpdateUnused => ("Older than the game file: not used", "M\u{e1}s antigua que el archivo del juego: no se usa"),
    ExtrasDlcNeedsKeys => ("Needs newer keys than yours", "Necesita claves m\u{e1}s nuevas que las tuyas"),
    ExtrasDlcCount => ("{n} DLC", "{n} DLC"),
    JoinVersionDiffers => ("Your version ({mine}) is not your friend's ({theirs}): you may not find each other in local wireless play.", "Tu versi\u{f3}n ({mine}) no es la de tu amigo ({theirs}): puede que no se encuentren en el modo inal\u{e1}mbrico local."),
    JoinDlcMissing => ("Your friend plays with DLC you do not have: {list}.", "Tu amigo juega con DLC que no tienes: {list}."),
    JoinDlcExtra => ("You play with DLC your friend does not have: {list}.", "Juegas con DLC que tu amigo no tiene: {list}."),
    ListAndMore => ("{list} and {n} more", "{list} y {n} m\u{e1}s"),
    PlayPreparing => ("Getting the game ready\u{2026}", "Preparando el juego\u{2026}"),
    ConnectionSection => ("Connection", "Conexi\u{f3}n"),
    ConnectionSectionText => ("Overlan picks the best way by itself. Change it only if a network gives you trouble.", "Overlan elige solo la mejor forma. C\u{e1}mbialo solo si una red te da problemas."),
    ServerTransportTitle => ("Server connection", "Conexi\u{f3}n con el servidor"),
    ChoiceAuto => ("Automatic", "Autom\u{e1}tico"),
    ChoiceForceUdp => ("Force UDP", "Forzar UDP"),
    ChoiceForceTcp => ("Force TCP", "Forzar TCP"),
    TransportAutoHelp => ("UDP, the fastest. TCP only while your network blocks UDP, and back to UDP as soon as it works.", "UDP, lo m\u{e1}s r\u{e1}pido. TCP solo mientras tu red bloquee UDP, y de vuelta a UDP en cuanto funcione."),
    TransportUdpHelp => ("Always UDP. If the network blocks it, Overlan still connects over TCP and keeps retrying UDP.", "Siempre UDP. Si la red lo bloquea, Overlan conecta igual por TCP y sigue probando UDP."),
    TransportTcpHelp => ("Always TCP, for networks that cut UDP. A bit more lag.", "Siempre TCP, para redes que cortan UDP. Algo m\u{e1}s de lag."),
    TransportNowUdp => ("Now: UDP.", "Ahora: UDP."),
    TransportNowTcpChosen => ("Now: TCP, as you chose.", "Ahora: TCP, como elegiste."),
    TransportNowTcpBlocked => ("Now: TCP. Your network seems to block UDP; trying UDP again in {secs} s.", "Ahora: TCP. Tu red parece bloquear UDP; se vuelve a probar UDP en {secs} s."),
    TransportNowTcpForcedUdp => ("Now: TCP. You chose UDP, but this network blocks it; trying UDP again in {secs} s.", "Ahora: TCP. Elegiste UDP, pero esta red lo bloquea; se vuelve a probar UDP en {secs} s."),
    TransportNowUdpForcedTcp => ("Now: UDP. You chose TCP, but the server does not answer over TCP; trying again every 5 minutes.", "Ahora: UDP. Elegiste TCP, pero el servidor no responde por TCP; se vuelve a probar cada 5 minutos."),
    TransportNowOffline => ("Now: not connected.", "Ahora: sin conexi\u{f3}n."),
    TransportTcpChosen => ("TCP (chosen)", "TCP (elegido)"),
    TransportTcpChosenTip => ("How your traffic travels.\n**TCP**: as you chose in Settings.\n> It works, with a bit more lag.", "C\u{f3}mo viaja tu tr\u{e1}fico.\n**TCP**: como elegiste en Ajustes.\n> Funciona, con algo m\u{e1}s de lag."),
    PathChoiceTitle => ("Path to members", "Camino a los miembros"),
    ChoiceDirect => ("Direct", "Directo"),
    ChoiceShortcut => ("Shortcut", "Atajo"),
    ChoiceRelay => ("Server", "Servidor"),
    PathAutoHelp => ("The fastest path to each member, measured all the time.", "El camino m\u{e1}s r\u{e1}pido a cada miembro, medido todo el tiempo."),
    PathDirectHelp => ("Straight to each member when possible; otherwise the fastest path left.", "Directo a cada miembro cuando se pueda; si no, el camino m\u{e1}s r\u{e1}pido que quede."),
    PathShortcutHelp => ("Through another member who reaches both of you directly; otherwise the fastest path.", "Por otro miembro que llega directo a los dos; si no, el camino m\u{e1}s r\u{e1}pido."),
    PathRelayHelp => ("Everything through the server: steadier on some networks, a bit more lag.", "Todo por el servidor: m\u{e1}s estable en algunas redes, algo m\u{e1}s de lag."),
    PathNowAll => ("Now: every online member uses it.", "Ahora: todos los miembros conectados lo usan."),
    PathNowSome => ("Now: not possible with {names}. Open a member to see why.", "Ahora: no es posible con {names}. Abre un miembro para ver por qu\u{e9}."),
    PathChosenByYou => ("You chose this path in Settings.", "Elegiste este camino en Ajustes."),
    NoteDirectBothStrict => ("Can't connect directly with {name}: both routers are strict.", "No se puede conectar directo con {name}: ambos routers son estrictos."),
    NoteDirectServerTcp => ("Can't connect directly with {name}: this PC reaches the server over TCP.", "No se puede conectar directo con {name}: este equipo llega al servidor por TCP."),
    NoteDirectNotOpen => ("The direct connection with {name} is not open yet; Overlan keeps trying.", "La conexi\u{f3}n directa con {name} a\u{fa}n no est\u{e1} abierta; Overlan sigue intent\u{e1}ndolo."),
    NoteShortcutUnsupported => ("No shortcut to {name}: their Overlan is too old for shortcuts.", "Sin atajo hacia {name}: su Overlan es demasiado antiguo para atajos."),
    NoteShortcutNoMember => ("No shortcut to {name}: no other online member reaches both of you directly.", "Sin atajo hacia {name}: ning\u{fa}n otro miembro conectado llega directo a los dos."),
    NoteRelayServerDown => ("Can't go through the server to {name}: the server cannot be reached right now.", "No se puede pasar por el servidor hacia {name}: ahora mismo no hay conexi\u{f3}n con el servidor."),
    UsingRelay => ("Using the server.", "Usando el servidor."),
    UsingDirect => ("Using the direct connection.", "Usando la conexi\u{f3}n directa."),
    UsingShortcut => ("Using a shortcut.", "Usando un atajo."),
    // The sidebar and the room bar
    ChatMention => ("Mention someone", "Mencionar a alguien"),
    OnlineNow => ("Online now", "En l\u{ed}nea ahora"),
    RoomOpen => ("Open", "Abierta"),
    RoomOpening => ("Opening the room\u{2026}", "Abriendo la sala\u{2026}"),
    SeatsTaken => ("{n} of {max}", "{n} de {max}"),
    // Members: the list and the inspector
    Mention => ("Mention", "Mencionar"),
    Role => ("Role", "Rol"),
    BandGood => ("Great for playing", "Ideal para jugar"),
    BandMid => ("Playable, some delay", "Jugable, algo de retraso"),
    BandBad => ("Noticeable lag", "Lag notable"),
    BandGoodRange => ("Under 70 ms", "Menos de 70 ms"),
    BandMidRange => ("70 to 150 ms", "De 70 a 150 ms"),
    BandBadRange => ("Over 150 ms", "M\u{e1}s de 150 ms"),
    NoteUdp => ("The best for games", "Lo mejor para jugar"),
    NoteTcp => ("Your network blocks UDP", "Tu red bloquea UDP"),
    NoteTcpChosen => ("Chosen in Settings", "Elegido en Ajustes"),
    NoteRouterNormal => ("Can open direct routes", "Permite rutas directas"),
    NoteRouterStrict => ("Direct routes are harder", "Dificulta las rutas directas"),
    NoteAddress => ("Games on LAN use it", "La usan los juegos en red local"),
    NoteRole => ("The owner manages the network.", "El propietario gestiona la red."),
    VersionSame => ("The same as yours.", "La misma que la tuya."),
    VersionOther => ("Not the same as yours.", "No es la misma que la tuya."),
    InThisNetwork => ("In this network", "En esta red"),
    LastOnline => ("Last online", "\u{da}ltima conexi\u{f3}n"),
    HowDataReaches => ("How your data reaches {name}", "C\u{f3}mo llegan tus datos a {name}"),
    KindDirectText => ("From PC to PC, the fastest.", "De PC a PC, la m\u{e1}s r\u{e1}pida."),
    KindServerText => ("Through the Overlan server, when a router blocks the direct one.", "Por el servidor de Overlan, cuando un router bloquea la directa."),
    KindShortcutText => ("Through another member who reaches them faster.", "Por otro miembro que llega m\u{e1}s r\u{e1}pido."),
    RoomYours => ("Your room", "Tu sala"),
    RoomView => ("View room", "Ver sala"),
    RoomPlayers => ("In this game", "En esta partida"),
    RoomOthers => ("Online, not in this game", "En l\u{ed}nea, fuera de esta partida"),
    PlayerHost => ("Host", "Anfitri\u{f3}n"),
    PlayerOwnCopy => ("Own copy", "Su propia copia"),
    PlayerScreen => ("Screen", "Pantalla"),
    WayOwnCopyText => ("A friend who has the game plays it on their own PC.", "Quien tiene el juego lo juega en su propio PC."),
    WayScreenText => ("Only your PC runs the game; friends see your screen and play with their own controller. They do not need the game.", "Solo tu PC ejecuta el juego; tus amigos ven tu pantalla y juegan con su propio mando. No necesitan el juego."),
    // States the UI audit found unclear
    MembersSummaryAlone => ("Only you for now", "Por ahora solo est\u{e1}s t\u{fa}"),
    PlayersOne => ("1 player", "1 jugador"),
    PlayersExact => ("{n} players", "{n} jugadores"),
    PlayersAuto => ("Auto", "Autom\u{e1}tico"),
    MenuPlayers => ("Players\u{2026}", "Jugadores\u{2026}"),
    PlayersPickHelp => ("Overlan knows how many players most games take. If this one takes a different number, set it here: its room waits for that many players and no more.", "Overlan sabe cu\u{e1}ntos jugadores admiten la mayor\u{ed}a de los juegos. Si este admite otra cantidad, ind\u{ed}cala aqu\u{ed}: su sala espera a esa cantidad de jugadores y no m\u{e1}s."),
    StatusInstalling => ("Installing\u{2026}", "Instalando\u{2026}"),
    LibraryScanning => ("Looking for games\u{2026}", "Buscando juegos\u{2026}"),
    PlayNeedsConnection => ("Connect to play with friends.", "Con\u{e9}ctate para jugar con amigos."),
    UpdatesNotes => ("What's new in {version}", "Novedades de {version}"),

    // Diagnostic reports
    FailUnsupported => (
        "Your network's server can't take reports yet. Ask its owner to update it.",
        "El servidor de tu red todav\u{ed}a no recibe informes. P\u{ed}dele al due\u{f1}o que lo actualice."
    ),
    DiagSection => ("Diagnostics", "Diagn\u{f3}sticos"),
    DiagToggle => ("Send diagnostics to the network's owner", "Enviar diagn\u{f3}sticos al due\u{f1}o de la red"),
    DiagToggleHelp => (
        "Overlan Play sends your network's owner a summary of each game and, if it crashes, a crash report, so they can fix problems. They hold numbers and errors, never your game, screen, voice or chats. They are sent when no game is running. While you watch a friend's game, that friend's PC notes how well the picture arrives here.",
        "Overlan Play env\u{ed}a al due\u{f1}o de tu red un resumen de cada partida y, si falla, un informe del fallo, para que pueda arreglar problemas. Solo llevan n\u{fa}meros y errores, nunca tu juego, tu pantalla, tu voz ni tus chats. Se env\u{ed}an cuando no hay ninguna partida en curso. Mientras ves el juego de un amigo, su PC anota c\u{f3}mo de bien llega aqu\u{ed} la imagen."
    ),
    DebugToggle => ("Debug mode", "Modo de depuraci\u{f3}n"),
    DebugText => (
        "Collects more while you play, to find out why a game looks or runs badly.",
        "Recoge m\u{e1}s datos mientras juegas, para averiguar por qu\u{e9} un juego se ve o va mal."
    ),
    DebugSave => ("Save debug file", "Guardar archivo"),
    DebugSaved => ("The debug file is on your desktop", "El archivo est\u{e1} en tu escritorio"),
    DebugHelp => (
        "Turn it on, play for a minute or two where it looks bad, then save the debug file and send it to whoever helps you. It holds the logs of the last games, your game settings, the paths to your friends (with addresses) and a few pictures of the shared game. Nothing is sent by itself.",
        "Act\u{ed}valo, juega uno o dos minutos donde se vea mal, guarda el archivo y m\u{e1}ndaselo a quien te ayude. Lleva los registros de las \u{fa}ltimas partidas, tus ajustes de juego, los caminos a tus amigos (con direcciones) y unas pocas im\u{e1}genes del juego compartido. Nada se env\u{ed}a por s\u{ed} solo."
    ),
    DiagNotice => (
        "Diagnostics are sent to your network's owner to fix problems.",
        "Los diagn\u{f3}sticos se env\u{ed}an al due\u{f1}o de tu red para arreglar problemas."
    ),
    DiagNoticeOk => ("Got it", "Entendido"),
    DiagNoticeOff => ("Turn off", "Desactivar"),
    ReportProblem => ("Report a problem", "Reportar problema"),
    ReportProblemHelp => (
        "Say in one line what went wrong. The summary of your last game and the end of the log go with it, to your network's owner.",
        "Cuenta en una l\u{ed}nea qu\u{e9} fall\u{f3}. Se adjuntan el resumen de tu \u{fa}ltima partida y el final del registro, y le llegan al due\u{f1}o de tu red."
    ),
    ReportProblemPlaceholder => ("What went wrong?", "\u{bf}Qu\u{e9} fall\u{f3}?"),
    ReportProblemSend => ("Send report", "Enviar informe"),
    ReportQueued => (
        "Report ready. It reaches your network's owner shortly.",
        "Informe listo. Le llega al due\u{f1}o de tu red en breve."
    ),
    AdminReports => ("Reports", "Informes"),
    AdminReportsText => (
        "What your members' computers sent to help fix problems. Only you can read them; the server keeps them for 30 days.",
        "Lo que enviaron los equipos de tus miembros para ayudar a arreglar problemas. Solo t\u{fa} puedes leerlos; el servidor los guarda 30 d\u{ed}as."
    ),
    ReportsEmpty => ("No reports yet", "Todav\u{ed}a no hay informes"),
    ReportsEmptyText => (
        "Game summaries and crash reports from your members show up here.",
        "Aqu\u{ed} aparecen los res\u{fa}menes de partidas y los informes de fallos de tus miembros."
    ),
    ReportsMore => ("Show more", "Mostrar m\u{e1}s"),
    ReportsOpen => ("Open", "Abrir"),
    ReportsBack => ("All reports", "Todos los informes"),
    ReportsSave => ("Save to a folder", "Guardar en una carpeta"),
    ReportSaved => ("Report saved", "Informe guardado"),
    ReportUnreadable => (
        "This report is from a newer version of Overlan and can't be shown here. Save it to read it.",
        "Este informe es de una versi\u{f3}n m\u{e1}s nueva de Overlan y no se puede mostrar aqu\u{ed}. Gu\u{e1}rdalo para leerlo."
    ),
    ReportKindSession => ("Game", "Partida"),
    ReportKindCrash => ("Crash", "Fallo"),
    ReportKindProblem => ("Problem", "Problema"),
    RdMember => ("Member", "Miembro"),
    RdWhen => ("Received", "Recibido"),
    RdKind => ("Kind", "Tipo"),
    RdGame => ("Game", "Juego"),
    RdConsole => ("Console", "Consola"),
    RdProblem => ("Described", "Descripci\u{f3}n"),
    RdCrash => ("Crash", "Fallo"),
    RdCrashAt => ("{what} at {at}", "{what} en {at}"),
    RdMessage => ("Message", "Mensaje"),
    RdRan => ("Ran for", "Funcion\u{f3} durante"),
    RdInDriver => ("Inside a video driver", "Dentro de un controlador de v\u{ed}deo"),
    RdLastFps => ("Frame rate before", "Fotogramas por segundo antes"),
    RdBacktrace => ("Backtrace", "Traza"),
    RdMode => ("Played as", "Modo"),
    RdLength => ("Length", "Duraci\u{f3}n"),
    RdFps => ("Frame rate", "Fotogramas por segundo"),
    RdFpsValue => (
        "median {median}, slowest 1%: {low} (aimed at {target})",
        "mediana {median}, el 1% m\u{e1}s lento: {low} (objetivo {target})"
    ),
    RdPlayer => ("Player", "Jugador"),
    RdPing => ("ping {median} ms (worst {worst})", "ping {median} ms (peor {worst})"),
    RdJitter => ("jitter {ms} ms", "variaci\u{f3}n {ms} ms"),
    RdLoss => ("loss {permille} per thousand", "p\u{e9}rdida {permille} por mil"),
    RdRollback => ("Rollback", "Rollback"),
    RdRollbackValue => (
        "{rewinds} rewinds, deepest {deepest} frames, {stalled} stalls, input delay {delay}",
        "{rewinds} retrocesos, el m\u{e1}s hondo de {deepest} fotogramas, {stalled} esperas, retraso de entrada {delay}"
    ),
    RdAudio => ("Sound", "Sonido"),
    RdAudioValue => ("{underruns} underruns, {breaks} breaks", "{underruns} cortes, {breaks} pausas"),
    RdEncoder => ("Encoder", "Codificador"),
    RdDecoder => ("Decoder", "Decodificador"),
    RdFallbacks => ("Encoders that failed", "Codificadores que fallaron"),
    RdStalls => ("Times the PC could not keep up", "Veces que el PC no dio abasto"),
    RdDesync => ("Desync", "Desincronizaci\u{f3}n"),
    RdDesyncValue => ("frame {frame} ({sums})", "fotograma {frame} ({sums})"),
    RdOs => ("System", "Sistema"),
    RdGpu => ("Graphics", "Gr\u{e1}ficos"),
    RdRenderer => ("OpenGL", "OpenGL"),
    RdPads => ("Controllers", "Mandos"),
    RdFailedEncoders => ("Encoders that crashed", "Codificadores que se cayeron"),
    RdVersions => ("Versions", "Versiones"),
    RdVersionsValue => (
        "player {play}, app {app}, core {core}",
        "reproductor {play}, app {app}, n\u{fa}cleo {core}"
    ),
    RdService => ("Service", "Servicio"),
    RdNatStrict => ("strict NAT", "NAT estricto"),
    RdNatOpen => ("open NAT", "NAT abierto"),
    RdLog => ("End of the log", "Final del registro"),

    // Settings and owner tools: the list and its inspector
    InUseWithEach => ("In use with each member", "En uso con cada miembro"),
    GoodToKnow => ("Good to know", "Conviene saber"),
    ServerPing => ("Ping to the server", "Ping al servidor"),
    ServerPingNote => ("Under 70 ms is great for playing.", "Menos de 70 ms es ideal para jugar."),
    UdpNote => ("Fast, the best option for games.", "R\u{e1}pido, lo ideal para jugar."),
    TcpNote => ("It works, with a bit more lag.", "Funciona, con algo m\u{e1}s de lag."),
    TcpName => ("TCP", "TCP"),
    TcpMeaning => ("For networks that block UDP. It works, with a bit more lag.", "Para redes que bloquean UDP. Funciona, con algo m\u{e1}s de lag."),
    RouterNormal => ("Normal router", "Router normal"),
    RouterNormalNote => ("Overlan can open a direct route.", "Overlan puede abrir una ruta directa."),
    RouterStrict => ("Strict router", "Router estricto"),
    RouterStrictNote => ("Common on mobile data and some providers; traffic goes through the server.", "Habitual en datos m\u{f3}viles y algunos proveedores; el tr\u{e1}fico pasa por el servidor."),
    AddressNote => ("Share it when a game asks for the host's IP.", "Comp\u{e1}rtela cuando un juego pida la IP del anfitri\u{f3}n."),
    NowChosen => ("Now: {choice}", "Ahora: {choice}"),
    RepairShort => ("Use this if games can't see each other.", "\u{da}salo si los juegos no se ven entre s\u{ed}."),
    RepairWhen => ("When games can't see each other", "Cuando los juegos no se ven entre s\u{ed}"),
    RepairWhat => ("It reapplies the network settings on this computer.", "Vuelve a aplicar la configuraci\u{f3}n de red de este equipo."),
    WhatItDoes => ("What it does", "Qu\u{e9} hace"),
    LeaveShort => ("This device will disconnect and forget the network.", "Este equipo se desconectar\u{e1} y olvidar\u{e1} la red."),
    LeaveBefore => ("Before you leave", "Antes de salir"),
    SwitchedOn => ("On", "Activado"),
    SwitchedOff => ("Off", "Desactivado"),
    ReportName => ("Overlan diagnostics", "Diagn\u{f3}stico de Overlan"),
    CreditLicense => ("Licence", "Licencia"),
    InviteTheMessage => ("The message", "El mensaje"),
    InviteDetails => ("Details", "Detalles"),
    InvitePending => ("Pending", "Pendiente"),
    InvitePendingNote => ("Nobody has used it yet.", "Nadie la ha usado todav\u{ed}a."),
    InviteExpires => ("Expires in", "Caduca en"),
    InviteExpiresNote => ("Codes expire after 7 days.", "Los c\u{f3}digos caducan a los 7 d\u{ed}as."),
    InviteWorks => ("Works", "Sirve"),
    InviteOnce => ("Once", "Una vez"),
    InviteOnceNote => ("Create a code for each person.", "Crea un c\u{f3}digo para cada persona."),
    InviteJoinsAs => ("Joins as", "Entra como"),
    InviteJoinsAsNote => ("The owner manages the network.", "El propietario administra la red."),
    InviteCodeOnce => ("Each code works once.", "Cada c\u{f3}digo sirve una sola vez."),
    InviteJustCreated => ("Just created", "Reci\u{e9}n creada"),
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const FAILURES: [FailureCode; 15] = [
        FailureCode::InvalidCode,
        FailureCode::CodeRejected,
        FailureCode::Unreachable,
        FailureCode::NotJoined,
        FailureCode::Offline,
        FailureCode::Forbidden,
        FailureCode::NotFound,
        FailureCode::InvalidInput,
        FailureCode::AdapterFailed,
        FailureCode::UpdateCheckFailed,
        FailureCode::NoUpdate,
        FailureCode::UpdateFailed,
        FailureCode::Busy,
        FailureCode::Unsupported,
        FailureCode::Internal,
    ];

    fn placeholders(text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let Some(end) = rest[start..].find('}') else { break };
            found.insert(rest[start + 1..start + end].to_owned());
            rest = &rest[start + end + 1..];
        }
        found
    }

    #[test]
    fn every_key_has_text_in_every_language() {
        for &key in Key::ALL {
            for lang in Lang::ALL {
                assert!(!lang.t(key).trim().is_empty(), "{key:?} is empty in {lang:?}");
            }
        }
    }

    #[test]
    fn languages_use_the_same_placeholders() {
        for &key in Key::ALL {
            assert_eq!(
                placeholders(Lang::En.t(key)),
                placeholders(Lang::Es.t(key)),
                "{key:?} differs in its placeholders"
            );
        }
    }

    #[test]
    fn spanish_is_actually_translated() {
        // Names and symbols that legitimately read the same in both languages.
        let shared = [
            Key::TransportUdp,
            Key::OnboardCodePlaceholder,
            Key::NavChat,
            Key::SettingsGeneral,
            Key::ColumnPing,
            Key::NatEasy,
            Key::Seconds,
            Key::RdRollback,
            Key::FilterOriginal,
            Key::FilterCrt,
            Key::RdRenderer,
            Key::ExtrasDlcCount,
            Key::TcpName,
        ];
        for &key in Key::ALL {
            if !shared.contains(&key) {
                assert_ne!(Lang::En.t(key), Lang::Es.t(key), "{key:?} was left untranslated");
            }
        }
    }

    #[test]
    fn every_failure_code_has_a_distinct_text() {
        for lang in Lang::ALL {
            let texts: BTreeSet<_> = FAILURES.iter().map(|&code| lang.failure(code)).collect();
            assert_eq!(texts.len(), FAILURES.len(), "{lang:?}");
        }
    }

    #[test]
    fn placeholders_are_filled() {
        let text = Lang::Es.tf(Key::RemoveTitle, &[("name", "Luis")]);
        assert_eq!(text, "\u{bf}Quitar a Luis?");
        let text = Lang::En.tf(Key::AgoMinutes, &[("n", "5")]);
        assert_eq!(text, "5 min ago");
    }

    #[test]
    fn locale_tags_map_to_languages() {
        assert_eq!(Lang::from_locale("es-MX"), Some(Lang::Es));
        assert_eq!(Lang::from_locale("es_ES.UTF-8"), Some(Lang::Es));
        assert_eq!(Lang::from_locale("EN-us"), Some(Lang::En));
        assert_eq!(Lang::from_locale("fr-FR"), None);
        assert_eq!(Lang::from_locale(""), None);
    }

    #[test]
    fn language_is_stored_as_a_short_code() {
        let json = serde_json::to_string(&Lang::Es).unwrap_or_default();
        assert_eq!(json, r#""es""#);
    }

    #[test]
    fn being_offline_names_the_menu_entry_that_connects() {
        for lang in Lang::ALL {
            for key in [Key::FailOffline, Key::EmptyOfflineText] {
                assert!(lang.t(key).contains(lang.t(Key::PowerConnect)), "{}", lang.t(key));
            }
        }
    }
}
