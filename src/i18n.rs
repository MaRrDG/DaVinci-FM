//! Every text the bot shows on Discord, in Romanian and English, in one place.
//!
//! Tone: the same affectionate manele-TV / club parody as the website
//! (`src/site/landing.html`). No emoji, nobody real is the butt of a joke, and the source
//! station is never named. Error texts say what is wrong and what to do first; the joke
//! comes second.
//!
//! A message is a [`Key`]; each key has a pool of variants per language and [`say`] picks
//! one at random. Placeholders (`{c}` channel id, `{n}` number, ...) are filled by the caller.

use std::hash::{BuildHasher, Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Ro,
    En,
}

impl Lang {
    #[cfg(test)]
    pub const ALL: [Lang; 2] = [Lang::Ro, Lang::En];

    /// Romanian for Discord's `ro` locale, English for everything else.
    pub fn from_locale(locale: &str) -> Self {
        let l = locale.trim().to_ascii_lowercase();
        if l == "ro" || l.starts_with("ro-") || l.starts_with("ro_") {
            Lang::Ro
        } else {
            Lang::En
        }
    }
}

macro_rules! keys {
    ($($name:ident),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Key { $($name),* }
        impl Key {
            #[cfg(test)]
            pub const ALL: &'static [Key] = &[$(Key::$name),*];
        }
    };
}

keys! {
    // Replies.
    GuildOnly, Cooldown, NotInVoice, Stage, NoPermission, Full, CannotCheck,
    Started, Moved, AlreadyPlaying, AtCapacity, JoinFailed, Stopped,
    NothingPlaying, NothingPlayingHint,
    VolumeLow, VolumeNormal, VolumeLoud, VolumeStored, VolumeNotInChannel, VolumeInvalid,
    // Embeds.
    LiveTitle, NowSong, NowLine, Footer, VolumeLabel, JokeDedication, AutoLeft, Unavailable,
    MutedLeave, Kicked,
    HelpTitle, HelpIntro, HelpMenuTitle, HelpMenu, HelpBill, HelpLinksTitle, HelpLinks,
    HelpFooter,
    // Command registration.
    CmdRadio, CmdStop, CmdNow, CmdHelp, CmdVolume, OptLevel,
    CmdDedication, OptFor, OptMessage, OptText, CmdDedications, OptState, StateOn, StateOff,
    // User dedications.
    UserDedication, UserDedicationText, PresenceDedication, Fan,
    DedicationAccepted, DedicationQueued, DedicationsOffHere, DedicationsOffGlobal,
    DedicationNotPlaying, DedicationNotInChannel, DedicationTargetBot, DedicationTargetMissing,
    DedicationUserLimit, DedicationGuildLimit, DedicationQueueFull,
    RejectLink, RejectMention, RejectDigits, RejectHidden, RejectCaps, RejectSpam, RejectWord,
    RejectLength,
    DedicationsTurnedOn, DedicationsTurnedOff, DedicationsNeedPermission,
}

impl Key {
    /// The variants of this message in `lang` (never empty).
    pub fn pool(self, lang: Lang) -> &'static [&'static str] {
        use Key::*;
        use Lang::*;
        match (self, lang) {
            (GuildOnly, Ro) => &["Comanda funcționează doar pe un server."],
            (GuildOnly, En) => &["This command only works in a server."],

            (Cooldown, Ro) => &[
                "Prea repede. Mai așteaptă {n}s. Ușor, barosane, că nu e pe fugă.",
                "Mai așteaptă {n}s. Și lăutarii își trag sufletul.",
                "Încă {n}s și se rezolvă. Graba strică dedicația.",
            ],
            (Cooldown, En) => &[
                "Too fast. Try again in {n}s. Easy, boss, the party is not going anywhere.",
                "Wait {n}s. Even the band needs to breathe.",
                "Give it {n}s. Good things come to those who do not spam.",
            ],

            (NotInVoice, Ro) => &[
                "Intră mai întâi într-un canal de voce, apoi folosește `/radio`.",
                "Intră pe un canal de voce și scrie iar `/radio`. Nu pot cânta în hol.",
                "Nu ești pe niciun canal de voce. Intră pe unul, apoi `/radio`, și vin cu boxele.",
            ],
            (NotInVoice, En) => &[
                "Join a voice channel first, then use `/radio`.",
                "You are not in a voice channel. Join one and run `/radio` again. I do not play in the hallway.",
                "Pick a voice channel, sit down, then `/radio`. I will bring the speakers.",
            ],

            (Stage, Ro) => &[
                "Canalele Stage (<#{c}>) nu sunt suportate încă. Folosește un canal de voce obișnuit.",
            ],
            (Stage, En) => &[
                "Stage channels (<#{c}>) are not supported yet. Use a regular voice channel.",
            ],

            (NoPermission, Ro) => &[
                "Nu am voie să intru sau să vorbesc în <#{c}>. Am nevoie de permisiunile **Connect** și **Speak**.",
                "Nu mă lasă paza în <#{c}>. Dă-mi permisiunile **Connect** și **Speak** și intru.",
                "Am rămas la ușă la <#{c}>: îmi lipsesc permisiunile **Connect** și **Speak**.",
            ],
            (NoPermission, En) => &[
                "I am not allowed to join or speak in <#{c}>. I need the **Connect** and **Speak** permissions.",
                "Security will not let me into <#{c}>. Give me **Connect** and **Speak** and I am in.",
                "Stuck at the door of <#{c}>: I am missing the **Connect** and **Speak** permissions.",
            ],

            (Full, Ro) => &[
                "Canalul <#{c}> este plin.",
                "Canalul <#{c}> este plin. Nu mai încape nici acordeonul.",
                "<#{c}> e plin ochi. Fă-mi un loc sau mărește limita canalului.",
            ],
            (Full, En) => &[
                "<#{c}> is full.",
                "<#{c}> is full. Not even room for the accordion.",
                "<#{c}> is packed. Free up a seat or raise the channel's user limit.",
            ],

            (CannotCheck, Ro) => &[
                "Nu pot verifica acum canalul de voce. Încearcă din nou în câteva secunde.",
            ],
            (CannotCheck, En) => &[
                "I cannot check the voice channel right now. Try again in a few seconds.",
            ],

            (Started, Ro) => &[
                "Am pornit manelele în <#{c}>.",
                "Am ajuns în <#{c}>, șefu'. Dă-i volum.",
                "Sunt în <#{c}>. De acum, fără invidie.",
                "S-a dat drumul la muzică în <#{c}>. Valoare.",
            ],
            (Started, En) => &[
                "Manele are on in <#{c}>.",
                "I am in <#{c}>, boss. Turn it up.",
                "Live in <#{c}>. The band never takes a break.",
                "Music is on in <#{c}>. Dance floor is open.",
            ],

            (Moved, Ro) => &[
                "M-am mutat în <#{c}>.",
                "Am mutat boxele în <#{c}>.",
                "Am venit după tine în <#{c}>. Cheful se ține unde ești tu.",
            ],
            (Moved, En) => &[
                "Moved to <#{c}>.",
                "Carried the speakers over to <#{c}>.",
                "Followed you to <#{c}>. The party is wherever you are.",
            ],

            (AlreadyPlaying, Ro) => &[
                "Deja cânt în <#{c}>.",
                "Deja cânt în <#{c}>. Mai tare de atât se cere cu `/volum`.",
                "Sunt deja în <#{c}>, la datorie.",
            ],
            (AlreadyPlaying, En) => &[
                "Already playing in <#{c}>.",
                "Already playing in <#{c}>. If you want it louder, that is `/volume`.",
                "I am already in <#{c}>, on duty.",
            ],

            (AtCapacity, Ro) => &[
                "DaVinci FM cântă pe prea multe servere acum. Încearcă din nou puțin mai târziu.",
            ],
            (AtCapacity, En) => &[
                "DaVinci FM is playing in too many servers right now. Try again a bit later.",
            ],

            (JoinFailed, Ro) => &["Nu am reușit să intru în canalul de voce. Încearcă din nou."],
            (JoinFailed, En) => &["I could not join the voice channel. Try again."],

            (Stopped, Ro) => &[
                "Gata, am oprit. Pa!",
                "Am plecat. Banii rămân la tine.",
                "Am strâns boxele. Când ți-e dor, `/radio`.",
                "Gata, liniște. Vecinii îți mulțumesc.",
                "Am plecat. Nota de plată rămâne zero.",
                "Am oprit muzica. Dedicațiile rămân valabile.",
                "Gata, am tras cortina. Ne vedem la următorul chef.",
                "Am ieșit de pe canal. Lanțul de aur îl iau cu mine.",
                "Pauză de masă. `/radio` când se aduce friptura.",
            ],
            (Stopped, En) => &[
                "Done, music is off. See you!",
                "I am out. Keep the change.",
                "Speakers packed. When you miss me: `/radio`.",
                "Silence it is. Your neighbours say thanks.",
                "Gone. Your bill is still zero.",
                "Music off. The dedications still stand.",
                "Curtain down. See you at the next party.",
                "Left the channel. I am taking the gold chain with me.",
                "Dinner break. `/radio` when the main course arrives.",
            ],

            (NothingPlaying, Ro) => &["Nu cânt nimic acum."],
            (NothingPlaying, En) => &["Nothing is playing right now."],

            (NothingPlayingHint, Ro) => &[
                "Nu cânt nimic acum. Pornește radioul cu `/radio`.",
                "E liniște aici. Scrie `/radio` și se rezolvă.",
            ],
            (NothingPlayingHint, En) => &[
                "Nothing is playing right now. Start the radio with `/radio`.",
                "It is quiet in here. `/radio` fixes that.",
            ],

            (VolumeLow, Ro) => &[
                "Volum {n}%. În șoaptă, să nu audă dușmanii.",
                "Volum {n}%. Manele de bibliotecă.",
                "Volum {n}%. Cât să nu se trezească copilul.",
            ],
            (VolumeLow, En) => &[
                "Volume {n}%. Whisper mode, so the rivals cannot hear.",
                "Volume {n}%. Library edition.",
                "Volume {n}%. Just enough not to wake the baby.",
            ],

            (VolumeNormal, Ro) => &[
                "Volum setat la {n}%.",
                "Volum {n}%. Cât trebuie.",
                "Volum {n}%. Așa zice și nașul că e bine.",
            ],
            (VolumeNormal, En) => &[
                "Volume set to {n}%.",
                "Volume {n}%. Just right.",
                "Volume {n}%. The godfather approves.",
            ],

            (VolumeLoud, Ro) => &[
                "Volum {n}%. Să audă tot cartierul.",
                "Volum {n}%. Peste 100 poate distorsiona, dar la nuntă nu se plânge nimeni.",
                "Volum {n}%. Am deschis și geamurile.",
            ],
            (VolumeLoud, En) => &[
                "Volume {n}%. The whole block can hear it now.",
                "Volume {n}%. Above 100 may distort, but nobody complains at a wedding.",
                "Volume {n}%. Windows are open too.",
            ],

            (VolumeStored, Ro) => &[
                "Am notat: volum {n}%. Se aplică data viitoare când pornești radioul cu `/radio`.",
            ],
            (VolumeStored, En) => &[
                "Noted: volume {n}%. It applies the next time you start the radio with `/radio`.",
            ],

            (VolumeNotInChannel, Ro) => &[
                "Intră în <#{c}> ca să schimbi volumul. De butoane umblă doar cine e la masă.",
            ],
            (VolumeNotInChannel, En) => &[
                "Join <#{c}> to change the volume. Only guests at the table touch the knobs.",
            ],

            (VolumeInvalid, Ro) => &["Volumul trebuie să fie între 1 și 150."],
            (VolumeInvalid, En) => &["The volume must be between 1 and 150."],

            (LiveTitle, _) => &["DaVinci FM · Live"],
            (NowSong, Ro) => &["Acum: {s}"],
            (NowSong, En) => &["Now: {s}"],
            (NowLine, Ro) => &[
                "Manele non-stop · LIVE",
                "Manele non-stop, în direct. Titlul nu-l știm, dar e hit.",
                "În direct. Lista de melodii e la lăutari, noi doar dăm volum.",
                "LIVE. Ce se aude e de calitate, ce urmează e surpriză.",
            ],
            (NowLine, En) => &[
                "Manele non-stop · LIVE",
                "Manele non-stop, live. We do not know the title, but it is a hit.",
                "Live. The band keeps the set list, we just bring the volume.",
                "LIVE. What you hear is quality, what comes next is a surprise.",
            ],
            (Footer, Ro) => &["/now · /stop · /volum"],
            (Footer, En) => &["/now · /stop · /volume"],
            (VolumeLabel, Ro) => &["Volum"],
            (VolumeLabel, En) => &["Volume"],

            (JokeDedication, Ro) => &[
                "Dedicație pentru toți cei de pe canal, să vă țină norocul.",
                "Pentru dușmani: volumul e bun, invidia e degeaba.",
                "Dedicație de la conducerea localului pentru cine a scris /radio: valoare.",
                "Pentru cumnatul care stă pe mute: te vedem, te salutăm.",
                "Salutăm tot Galațiul și pe toți cei de pe canal.",
                "Dedicație pentru vecini: ne cerem scuze, dar nu oprim.",
                "Pentru cine a intrat ultimul pe canal: ai venit la fix, acum începe.",
                "Dedicație pentru cine plătește curentul în seara asta: respect.",
                "Pentru fete, pentru frați și pentru unchiul care dansează oricum.",
                "Dedicație specială pentru cei care nu dorm: nici noi.",
            ],
            (JokeDedication, En) => &[
                "This one goes out to everyone in the channel. May your luck never buffer.",
                "For the rivals: the volume is fine, the envy is wasted.",
                "From the management to whoever typed /radio: pure class.",
                "For the cousin sitting on mute: we see you, we salute you.",
                "Shout-out to the whole neighbourhood and everyone in this channel.",
                "For the neighbours: we are sorry, but we are not stopping.",
                "For whoever joined last: perfect timing, it is just getting good.",
                "Dedicated to whoever pays the electricity bill tonight: respect.",
                "For the ladies, for the brothers, and for the uncle who dances anyway.",
                "A special one for those who cannot sleep: neither can we.",
            ],

            (AutoLeft, Ro) => &[
                "Am rămas singur pe canal. Sting lumina și plec. `/radio` când vă e dor.",
                "S-a spart gașca. Ne vedem la următoarea dedicație.",
                "Nu mai era nimeni, așa că am plecat. `/radio` și revin cu boxele.",
                "Fără public nu cânt. Scrieți `/radio` când se strânge lumea.",
                "A plecat și ultimul invitat. Am strâns scaunele și am ieșit.",
                "Am cântat un pic pentru pereți, apoi am plecat. Pereții au zis că a fost bine.",
                "Canalul e gol, eu sunt artist, nu paznic. Am plecat.",
                "S-a terminat cheful pe canal. Mă găsiți cu `/radio`.",
                "Am rămas doar eu și ecoul. L-am salutat și am plecat.",
            ],
            (AutoLeft, En) => &[
                "Everyone left, so I did too. When you miss me: `/radio`.",
                "The crew went home. See you at the next dedication.",
                "Nobody was listening, so I turned off the lights. `/radio` brings me back.",
                "I do not play to an empty room. Type `/radio` when the crowd is back.",
                "The last guest left. I stacked the chairs and walked out.",
                "Played a little for the walls, then left. The walls said it was great.",
                "Empty channel. I am a performer, not a night guard. Gone.",
                "Party is over in this channel. Find me with `/radio`.",
                "It was just me and the echo. We said goodbye.",
            ],

            (Unavailable, Ro) => &[
                "Stream indisponibil. Încearcă din nou mai târziu cu `/radio`.",
                "Stream indisponibil: s-a luat curentul la lăutari. Încearcă mai târziu cu `/radio`.",
                "Stream indisponibil momentan. Nu e de la tine. Încearcă mai târziu cu `/radio`.",
                "Stream indisponibil: a căzut semnalul la scenă. Am plecat; încearcă mai târziu cu `/radio`.",
                "Stream indisponibil. Formația e în pauză forțată. Revino mai târziu cu `/radio`.",
            ],
            (Unavailable, En) => &[
                "Stream unavailable. Try again later with `/radio`.",
                "Stream unavailable: the band lost power. Try again later with `/radio`.",
                "Stream unavailable for now. It is not you, it is us. Try `/radio` again later.",
                "Stream unavailable: the stage lost its signal. I left; try `/radio` again later.",
                "Stream unavailable. The band is on a forced break. Come back later with `/radio`.",
            ],

            (MutedLeave, Ro) => &[
                "Mi-ați dat mute de două minute. Am înțeles aluzia, plec cu demnitate.",
                "Mi-ați dat mute. Lăutarul nu cântă cu căluș, la revedere.",
                "Două minute pe mute. Un artist știe când nu e dorit. `/radio` dacă vă răzgândiți.",
                "Am cântat două minute cu microfonul tăiat. Strâng boxele și plec, fără supărare.",
                "Mute de două minute: am priceput. Vă las în liniște. `/radio` când vă e dor.",
                "Două minute de playback fără sunet. Nici la televizor nu se face așa. Am plecat.",
                "Dacă tot sunt pe mute, mă duc să număr banii în altă parte. Pa.",
                "Mi-ați tăiat microfonul. Nu mă supăr, dar nici nu stau. `/radio` când îl dați înapoi.",
            ],
            (MutedLeave, En) => &[
                "You have had me on mute for two minutes. I can take a hint. Leaving with dignity.",
                "Muted. A wedding singer does not perform gagged. Goodbye.",
                "Two minutes on mute. An artist knows when he is not wanted. `/radio` if you change your mind.",
                "I played two minutes to a dead mic. Packing the speakers, no hard feelings.",
                "Muted for two minutes: message received. Enjoy the silence. `/radio` when you miss me.",
                "Two minutes of lip-sync with no sound. Even TV does not do that. I am out.",
                "Since I am muted anyway, I will go count the tips somewhere else. Bye.",
                "You cut my mic. No hard feelings, but I am not staying. `/radio` when I get it back.",
            ],

            (Kicked, Ro) => &[
                "M-a scos paza din canal. Am plecat frumos, fără scandal. `/radio` dacă mă mai primiți.",
                "Am fost dat afară de pe canal. Se mai întâmplă și la case mai mari. `/radio` și revin.",
                "Cineva m-a deconectat. Nu întreb cine, nu port pică. `/radio` când e liber.",
                "Am fost condus la ieșire. Boxele rămân calde. `/radio` și o luăm de la capăt.",
            ],
            (Kicked, En) => &[
                "Security walked me out of the channel. I left quietly. `/radio` if you will have me back.",
                "I got disconnected. It happens in the best venues. `/radio` and I return.",
                "Someone pulled my plug. I am not asking who, no grudges. `/radio` when the coast is clear.",
                "I was shown the door. The speakers are still warm. `/radio` and we start over.",
            ],

            (HelpTitle, Ro) => &["DaVinci FM · Meniu VIP"],
            (HelpTitle, En) => &["DaVinci FM · VIP Menu"],
            (HelpIntro, Ro) => &[
                "Manele non-stop, direct în canalul tău de voce. Se comandă cu slash, direct pe chat.",
            ],
            (HelpIntro, En) => &[
                "Manele non-stop, straight into your voice channel. Order with a slash, right in the chat.",
            ],
            (HelpMenuTitle, Ro) => &["Lista de prețuri"],
            (HelpMenuTitle, En) => &["Price list"],
            (HelpMenu, Ro) => &[
                "`/radio` · intră în canalul tău de voce și pornește manelele. Gratis. Valoare inestimabilă.\n\
                 `/stop` · oprește muzica și iese din canal. Doar dacă sună nevasta.\n\
                 `/now` · ce se aude acum. Ca să știi ce ceri la dedicație.\n\
                 `/volum` · volumul pe server, de la 1 la 150. De la șoaptă la nuntă.\n\
                 `/dedicatie` · o dedicație pentru cineva de pe server. Pentru frați, dușmani și cumnați.\n\
                 `/dedicatii` · pornește sau oprește dedicațiile (Manage Server). Doar pentru patroni.\n\
                 `/help` · meniul ăsta. Pentru cumnatul venit prima oară.",
            ],
            (HelpMenu, En) => &[
                "`/radio` · joins your voice channel and starts the manele. Free. Priceless, really.\n\
                 `/stop` · stops the music and leaves. Only if your wife is calling.\n\
                 `/now` · what is playing. So you know what to request.\n\
                 `/volume` · server volume, 1 to 150. From whisper to wedding.\n\
                 `/dedication` · a dedication for someone in the server. For brothers, rivals and in-laws.\n\
                 `/dedications` · turns dedications on or off (Manage Server). Owners only.\n\
                 `/help` · this menu. For the cousin who just got here.",
            ],
            (HelpBill, Ro) => &["Nota de plată: 0 lei. Bacșișul se dă în respect."],
            (HelpBill, En) => &["Your bill: 0 lei. Tips are paid in respect."],
            (HelpLinksTitle, Ro) => &["Linkuri"],
            (HelpLinksTitle, En) => &["Links"],
            (HelpLinks, Ro) => &[
                "[Site]({site}) · [Adaugă pe server]({invite}) · [Termeni]({site}/terms) · [Confidențialitate]({site}/privacy)",
            ],
            (HelpLinks, En) => &[
                "[Website]({site}) · [Add to server]({invite}) · [Terms]({site}/terms) · [Privacy]({site}/privacy)",
            ],
            (HelpFooter, Ro) => &["Botul iese singur când rămâne singur în canal. E băiat educat."],
            (HelpFooter, En) => &["The bot leaves on its own when the channel is empty. Well raised."],

            (CmdRadio, Ro) => &["Intră în canalul tău de voce și pornește manelele, non-stop"],
            (CmdRadio, En) => &["Join your voice channel and play manele, non-stop"],
            (CmdStop, Ro) => &["Oprește radioul și iese din canalul de voce"],
            (CmdStop, En) => &["Stop the radio and leave the voice channel"],
            (CmdNow, Ro) => &["Arată melodia care se aude acum"],
            (CmdNow, En) => &["Show what is playing now"],
            (CmdHelp, Ro) => &["Ajutor: comenzi și linkuri"],
            (CmdHelp, En) => &["Help: commands and links"],
            (CmdVolume, Ro) => &["Setează volumul pe acest server (1-150, implicit 100)"],
            (CmdVolume, En) => &["Set the volume for this server (1-150, default 100)"],
            (OptLevel, Ro) => &["Volumul în procente, de la 1 la 150"],
            (OptLevel, En) => &["Volume in percent, 1 to 150"],
            (CmdDedication, Ro) => &["Fă o dedicație cuiva de pe server, ca la televizor"],
            (CmdDedication, En) => &["Send a dedication to someone in this server, music TV style"],
            (OptFor, Ro) => &["Pentru cine e dedicația"],
            (OptFor, En) => &["Who the dedication is for"],
            (OptMessage, Ro) => &["Alege dedicația"],
            (OptMessage, En) => &["Pick the dedication"],
            (OptText, Ro) => &["Opțional: câteva cuvinte de la tine (maximum 60 de caractere, fără linkuri)"],
            (OptText, En) => &["Optional: a few words of your own (60 characters at most, no links)"],
            (CmdDedications, Ro) => &["Pornește sau oprește dedicațiile pe acest server"],
            (CmdDedications, En) => &["Turn dedications on or off in this server"],
            (OptState, Ro) => &["Pornit sau oprit"],
            (OptState, En) => &["On or off"],
            (StateOn, Ro) => &["pornit"],
            (StateOn, En) => &["on"],
            (StateOff, Ro) => &["oprit"],
            (StateOff, En) => &["off"],

            (UserDedication, Ro) => &["Dedicație de la {a} pentru {t}: {m}"],
            (UserDedication, En) => &["Dedication from {a} to {t}: {m}"],
            (UserDedicationText, Ro) => &["Dedicație de la {a} pentru {t}: {m} „{x}”"],
            (UserDedicationText, En) => &["Dedication from {a} to {t}: {m} \"{x}\""],
            // Global presence: Romanian only, fixed template, sanitized names, no user text.
            (PresenceDedication, _) => &["Dedicație pentru {t} de la {a}"],
            (Fan, Ro) => &["un fan"],
            (Fan, En) => &["a fan"],

            (DedicationAccepted, Ro) => &[
                "Dedicația ta e pe ecran. Valoare.",
                "S-a dat dedicația. Să audă tot canalul.",
                "Am anunțat-o la microfon. Respect.",
            ],
            (DedicationAccepted, En) => &[
                "Your dedication is on screen. Pure class.",
                "Dedication announced. The whole channel knows now.",
                "Read out loud at the mic. Respect.",
            ],
            (DedicationQueued, Ro) => &[
                "Am notat dedicația. Mai sunt {n} înaintea ta, intră la rând.",
            ],
            (DedicationQueued, En) => &[
                "Dedication noted. There are {n} ahead of yours, it is in the queue.",
            ],
            (DedicationsOffHere, Ro) => &[
                "Dedicațiile sunt oprite pe acest server. Un admin le poate porni cu `/dedicatii`.",
            ],
            (DedicationsOffHere, En) => &[
                "Dedications are turned off in this server. An admin can turn them on with `/dedications`.",
            ],
            (DedicationsOffGlobal, Ro) => &["Dedicațiile sunt oprite momentan."],
            (DedicationsOffGlobal, En) => &["Dedications are switched off for now."],
            (DedicationNotPlaying, Ro) => &[
                "Dedicațiile se dau doar când cântă radioul. Pornește-l cu `/radio`.",
            ],
            (DedicationNotPlaying, En) => &[
                "Dedications only work while the radio is playing. Start it with `/radio`.",
            ],
            (DedicationNotInChannel, Ro) => &[
                "Intră în <#{c}> ca să dai o dedicație. Se strigă de la masă, nu din parcare.",
            ],
            (DedicationNotInChannel, En) => &[
                "Join <#{c}> to send a dedication. You shout it from the table, not from the parking lot.",
            ],
            (DedicationTargetBot, Ro) => &[
                "Dedicațiile sunt pentru oameni, nu pentru boți. Alege un membru al serverului.",
            ],
            (DedicationTargetBot, En) => &[
                "Dedications are for people, not bots. Pick a member of this server.",
            ],
            (DedicationTargetMissing, Ro) => &[
                "Nu găsesc persoana pe acest server. Alege un membru de aici.",
            ],
            (DedicationTargetMissing, En) => &[
                "I cannot find that person in this server. Pick a member from here.",
            ],
            (DedicationUserLimit, Ro) => &[
                "O dedicație la două minute de persoană. Mai așteaptă {n}s, să apuce și alții.",
            ],
            (DedicationUserLimit, En) => &[
                "One dedication per person every two minutes. Wait {n}s and let the others have a go.",
            ],
            (DedicationGuildLimit, Ro) => &[
                "Prea multe dedicații pe server în ultimele zece minute. Încearcă puțin mai târziu.",
            ],
            (DedicationGuildLimit, En) => &[
                "Too many dedications in this server in the last ten minutes. Try again a bit later.",
            ],
            (DedicationQueueFull, Ro) => &[
                "Sunt deja cinci dedicații la rând. Încearcă din nou după ce se mai citesc din ele.",
            ],
            (DedicationQueueFull, En) => &[
                "There are already five dedications waiting. Try again once a few have been read.",
            ],
            (RejectLink, Ro) => &["Textul nu poate conține linkuri sau adrese de site. Scoate-le și încearcă din nou."],
            (RejectLink, En) => &["The text cannot contain links or site addresses. Remove them and try again."],
            (RejectMention, Ro) => &["Textul nu poate conține @ sau #. Scrie doar cuvinte."],
            (RejectMention, En) => &["The text cannot contain @ or #. Plain words only."],
            (RejectDigits, Ro) => &["Textul nu poate conține numere lungi (de exemplu numere de telefon)."],
            (RejectDigits, En) => &["The text cannot contain long numbers (phone numbers, for example)."],
            (RejectHidden, Ro) => &["Textul conține caractere invizibile sau de control. Scrie-l din nou, simplu."],
            (RejectHidden, En) => &["The text contains invisible or control characters. Type it again, plainly."],
            (RejectCaps, Ro) => &["Prea multe majuscule. Scrie normal, se aude și așa."],
            (RejectCaps, En) => &["Too many capital letters. Write normally, we can hear you fine."],
            (RejectSpam, Ro) => &["Prea multe caractere repetate. Scrie textul normal."],
            (RejectSpam, En) => &["Too many repeated characters. Write the text normally."],
            (RejectWord, Ro) => &["Textul conține cuvinte care nu se spun la microfon. Schimbă-l și încearcă din nou."],
            (RejectWord, En) => &["The text contains words we do not say on the mic. Change it and try again."],
            (RejectLength, Ro) => &["Textul poate avea cel mult 60 de caractere."],
            (RejectLength, En) => &["The text can be 60 characters at most."],
            (DedicationsTurnedOn, Ro) => &["Dedicațiile sunt pornite pe acest server."],
            (DedicationsTurnedOn, En) => &["Dedications are now on in this server."],
            (DedicationsTurnedOff, Ro) => &["Dedicațiile sunt oprite pe acest server. Cele aflate la rând au fost șterse."],
            (DedicationsTurnedOff, En) => &["Dedications are now off in this server. The queued ones were removed."],
            (DedicationsNeedPermission, Ro) => &["Doar cine are permisiunea Manage Server poate porni sau opri dedicațiile. Cere unui administrator."],
            (DedicationsNeedPermission, En) => &["Only members with the Manage Server permission can turn dedications on or off. Ask an admin."],
        }
    }
}

/// A random `u64` without a dependency: std's randomly keyed hasher.
pub fn random() -> u64 {
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

/// An index into `len` items that differs from `prev` (when there is a choice).
pub fn pick_other(len: usize, prev: Option<usize>, rnd: u64) -> usize {
    match prev {
        Some(p) if len > 1 && p < len => {
            let i = (rnd % (len as u64 - 1)) as usize;
            if i >= p {
                i + 1
            } else {
                i
            }
        }
        _ if len > 0 => (rnd % len as u64) as usize,
        _ => 0,
    }
}

fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = template.to_owned();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// One random variant of `key` in `lang`, with `{name}` placeholders filled from `args`.
pub fn say(lang: Lang, key: Key, args: &[(&str, &str)]) -> String {
    let pool = key.pool(lang);
    fill(pool[pick_other(pool.len(), None, random())], args)
}

/// A random variant of `key` other than variant `prev`: `(index, text)`.
/// Callers remember the index so the same line never comes twice in a row.
pub fn say_other(
    lang: Lang,
    key: Key,
    prev: Option<usize>,
    args: &[(&str, &str)],
) -> (usize, String) {
    let pool = key.pool(lang);
    let idx = pick_other(pool.len(), prev, random());
    (idx, fill(pool[idx], args))
}

/// Variant `idx` (wrapping) of `key`: for lines which stay put until rotated.
pub fn nth(lang: Lang, key: Key, idx: usize, args: &[(&str, &str)]) -> String {
    let pool = key.pool(lang);
    fill(pool[idx % pool.len()], args)
}

/// The first variant: the plain wording (command descriptions, labels).
pub fn plain(lang: Lang, key: Key) -> &'static str {
    key.pool(lang)[0]
}

/// The volume reply fitting the level: quiet, normal or past 100%.
pub fn volume_key(level: u16) -> Key {
    match level {
        0..=30 => Key::VolumeLow,
        31..=100 => Key::VolumeNormal,
        _ => Key::VolumeLoud,
    }
}

/// Romanian count with its noun: `1 server`, `2 servere`, `20 de servere`.
/// The website's script counts servers and listeners with this rule (`nr` in
/// `site/landing.html`); this is its reference, checked by the tests.
#[cfg(test)]
pub fn ro_count(n: u64, one: &str, many: &str) -> String {
    let last_two = n % 100;
    if n == 1 {
        format!("1 {one}")
    } else if n == 0 || (1..20).contains(&last_two) {
        format!("{n} {many}")
    } else {
        format!("{n} de {many}")
    }
}

/// How the bot's status is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceKind {
    /// "Ascultă ..."
    Listening,
    /// "Se joacă ..."
    Playing,
    /// "Urmărește ..."
    Watching,
    /// Free text.
    Custom,
}

/// Rotating status lines. The presence is global, so Romanian only.
/// About every third line mentions `/radio`, so the command stays discoverable.
pub const PRESENCE: &[(PresenceKind, &str)] = &[
    (PresenceKind::Listening, "/radio · DaVinci FM"),
    (PresenceKind::Custom, "/radio · fără invidie"),
    (PresenceKind::Listening, "dedicații pentru dușmani"),
    (PresenceKind::Custom, "Numără banii pe canalul de voce"),
    (PresenceKind::Custom, "Bass pentru tot cartierul"),
    (PresenceKind::Watching, "cum mor dușmanii de ciudă"),
    (PresenceKind::Custom, "Meniu VIP: /radio, gratis"),
    (PresenceKind::Playing, "/radio până dimineața"),
    (
        PresenceKind::Custom,
        "Salutăm tot Galațiul și pe cine mai e treaz",
    ),
    (PresenceKind::Custom, "Scrie /radio și vin cu boxele"),
    (PresenceKind::Watching, "cine n-a scris încă /radio"),
    (
        PresenceKind::Custom,
        "Nota de plată: 0 lei, bacșiș în respect",
    ),
    (PresenceKind::Listening, "ce cere nașul"),
    (PresenceKind::Custom, "Costel încă n-a dat bormașina înapoi"),
    (PresenceKind::Custom, "Manele la maxim, invidia la minim"),
    (
        PresenceKind::Custom,
        "/radio: intrarea liberă, plecatul greu",
    ),
    (PresenceKind::Watching, "cum strălucește lanțul de aur"),
    (PresenceKind::Custom, "Program: non-stop. Pauză: niciodată."),
];

/// A preset dedication line users can pick (`/dedication message:`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    /// Stable id, used as the slash-command choice value.
    pub id: &'static str,
    pub ro: &'static str,
    pub en: &'static str,
}

impl Preset {
    pub fn text(&self, lang: Lang) -> &'static str {
        match lang {
            Lang::Ro => self.ro,
            Lang::En => self.en,
        }
    }
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "bine",
        ro: "să-ți meargă bine, valoare",
        en: "may everything go your way, legend",
    },
    Preset {
        id: "dusmani",
        ro: "pentru dușmani, să moară de ciudă",
        en: "for the rivals, may the envy keep them up at night",
    },
    Preset {
        id: "frate",
        ro: "că ești fratele meu",
        en: "because you are my brother",
    },
    Preset {
        id: "noroc",
        ro: "să te țină norocul și semnalul",
        en: "may your luck and your signal never drop",
    },
    Preset {
        id: "respect",
        ro: "cu respect, de la suflet",
        en: "with respect, straight from the heart",
    },
    Preset {
        id: "ziua",
        ro: "la mulți ani, să ne trăiești",
        en: "happy birthday, long may you reign",
    },
    Preset {
        id: "nas",
        ro: "pentru nașul, că fără el nu se face",
        en: "for the godfather, nothing happens without him",
    },
    Preset {
        id: "dor",
        ro: "că mi-e dor de tine, vino pe canal",
        en: "because I miss you, get in the channel",
    },
    Preset {
        id: "bani",
        ro: "să ai bani cât ai prieteni",
        en: "may your money match your friends list",
    },
    Preset {
        id: "gasca",
        ro: "pentru toată gașca, să fim sănătoși",
        en: "for the whole crew, good health to all of us",
    },
    Preset {
        id: "dans",
        ro: "să dansezi până dimineața",
        en: "may you dance until sunrise",
    },
    Preset {
        id: "sef",
        ro: "pentru șeful, că el plătește",
        en: "for the boss, because he is paying",
    },
    Preset {
        id: "iubire",
        ro: "cu drag, pentru sufletul meu",
        en: "with love, for my better half",
    },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn has_emoji(text: &str) -> bool {
        text.chars().any(|c| {
            ('\u{1F000}'..='\u{1FAFF}').contains(&c)
                || ('\u{2600}'..='\u{27BF}').contains(&c)
                || ('\u{2190}'..='\u{21FF}').contains(&c)
                || ('\u{2B00}'..='\u{2BFF}').contains(&c)
                || c == '\u{FE0F}'
                || c == '\u{200D}'
        })
    }

    fn all_copy() -> Vec<(String, &'static str)> {
        let mut all = Vec::new();
        for key in Key::ALL {
            for lang in Lang::ALL {
                for v in key.pool(lang) {
                    all.push((format!("{key:?}/{lang:?}"), *v));
                }
            }
        }
        for (kind, line) in PRESENCE {
            all.push((format!("presence {kind:?}"), *line));
        }
        for p in PRESETS {
            all.push((format!("preset {} ro", p.id), p.ro));
            all.push((format!("preset {} en", p.id), p.en));
        }
        all
    }

    #[test]
    fn locale_selection() {
        assert_eq!(Lang::from_locale("ro"), Lang::Ro);
        assert_eq!(Lang::from_locale("ro-RO"), Lang::Ro);
        assert_eq!(Lang::from_locale(" RO "), Lang::Ro);
        for other in ["en-US", "en-GB", "de", "hu", "", "romanian", "ru", "fr"] {
            assert_eq!(Lang::from_locale(other), Lang::En, "{other}");
        }
    }

    #[test]
    fn every_message_has_variants_in_both_languages() {
        for key in Key::ALL {
            for lang in Lang::ALL {
                let pool = key.pool(lang);
                assert!(!pool.is_empty(), "{key:?}/{lang:?} has no variant");
                for v in pool {
                    assert!(!v.trim().is_empty(), "{key:?}/{lang:?} empty variant");
                }
            }
            // Both languages take the same placeholders.
            for name in ["{c}", "{n}", "{s}", "{a}", "{t}", "{m}", "{x}", "{site}"] {
                let uses = |lang| key.pool(lang).iter().all(|v| v.contains(name));
                let any = |lang| key.pool(lang).iter().any(|v| v.contains(name));
                assert_eq!(any(Lang::Ro), any(Lang::En), "{key:?} {name}");
                if any(Lang::Ro) {
                    assert!(
                        uses(Lang::Ro) && uses(Lang::En),
                        "{key:?} {name} missing in a variant"
                    );
                }
            }
        }
        // The replies users see most have a real pool to rotate through.
        use Key::*;
        for (key, min, max) in [
            (Cooldown, 3, 5),
            (NotInVoice, 3, 5),
            (NoPermission, 3, 5),
            (Full, 3, 5),
            (Started, 3, 5),
            (Moved, 3, 5),
            (AlreadyPlaying, 3, 5),
            (VolumeLow, 3, 5),
            (VolumeNormal, 3, 5),
            (VolumeLoud, 3, 5),
            (NowLine, 3, 5),
            // Leaving has the biggest pools.
            (Stopped, 8, 10),
            (AutoLeft, 8, 10),
            (MutedLeave, 8, 10),
            (Unavailable, 5, 6),
            (Kicked, 4, 5),
        ] {
            for lang in Lang::ALL {
                let n = key.pool(lang).len();
                assert!((min..=max).contains(&n), "{key:?}/{lang:?}: {n} variants");
                let mut unique = key.pool(lang).to_vec();
                unique.sort_unstable();
                unique.dedup();
                assert_eq!(unique.len(), n, "{key:?}/{lang:?}: duplicate variant");
            }
        }
        assert!(JokeDedication.pool(Lang::Ro).len() >= 8);
        assert!(JokeDedication.pool(Lang::En).len() >= 8);
    }

    #[test]
    fn no_emoji_and_no_station_name_anywhere() {
        for (what, text) in all_copy() {
            assert!(!has_emoji(text), "emoji in {what}: {text}");
            let lower = text.to_lowercase();
            assert!(
                !lower.contains("tequila"),
                "station named in {what}: {text}"
            );
        }
        assert!(has_emoji("x \u{1F600}") && has_emoji("\u{2764}") && !has_emoji("ăâîșț · „”…"));
    }

    #[test]
    fn errors_say_what_to_do() {
        for lang in Lang::ALL {
            for v in Key::NotInVoice.pool(lang) {
                assert!(v.contains("`/radio`"), "{v}");
            }
            for v in Key::NoPermission.pool(lang) {
                assert!(v.contains("**Connect**") && v.contains("**Speak**"), "{v}");
            }
            for v in Key::Unavailable.pool(lang) {
                assert!(v.contains("`/radio`"), "{v}");
            }
            for v in Key::Cooldown.pool(lang) {
                assert!(v.contains("{n}s"), "{v}");
            }
        }
    }

    #[test]
    fn discord_limits_hold() {
        for lang in Lang::ALL {
            for key in [
                Key::CmdRadio,
                Key::CmdStop,
                Key::CmdNow,
                Key::CmdHelp,
                Key::CmdVolume,
                Key::OptLevel,
                Key::CmdDedication,
                Key::OptFor,
                Key::OptMessage,
                Key::OptText,
                Key::CmdDedications,
                Key::OptState,
            ] {
                let n = plain(lang, key).chars().count();
                assert!((1..=100).contains(&n), "{key:?}/{lang:?}: {n} chars");
            }
            assert!(plain(lang, Key::HelpMenu).chars().count() <= 1024);
        }
        assert!((10..=15).contains(&PRESETS.len()));
        for p in PRESETS {
            assert!(p.ro.chars().count() <= 100 && p.en.chars().count() <= 100);
            assert!(p.id.is_ascii() && !p.id.is_empty());
            assert_eq!(preset(p.id), Some(p));
        }
        let mut ids: Vec<&str> = PRESETS.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), PRESETS.len(), "duplicate preset id");
        assert_eq!(preset("nope"), None);
    }

    #[test]
    fn presence_lines() {
        assert!((15..=20).contains(&PRESENCE.len()));
        let radio = PRESENCE
            .iter()
            .filter(|(_, l)| l.contains("/radio"))
            .count();
        assert!(
            radio * 3 >= PRESENCE.len(),
            "only {radio} lines mention /radio"
        );
        for (_, line) in PRESENCE {
            assert!((3..=60).contains(&line.chars().count()), "{line}");
        }
        let kinds: Vec<PresenceKind> = PRESENCE.iter().map(|(k, _)| *k).collect();
        for kind in [
            PresenceKind::Listening,
            PresenceKind::Playing,
            PresenceKind::Watching,
            PresenceKind::Custom,
        ] {
            assert!(kinds.contains(&kind), "{kind:?} unused");
        }
    }

    #[test]
    fn picker_never_repeats_the_previous_line() {
        let len = PRESENCE.len();
        let mut prev = None;
        let mut seen = vec![false; len];
        for rnd in 0..5000u64 {
            let rnd = rnd.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 7;
            let i = pick_other(len, prev, rnd);
            assert!(i < len);
            assert_ne!(Some(i), prev, "repeated line {i}");
            seen[i] = true;
            prev = Some(i);
        }
        assert!(seen.iter().all(|s| *s), "some lines are never picked");
        assert_eq!(pick_other(1, Some(0), 7), 0);
        assert_eq!(pick_other(0, None, 7), 0);
        assert!(pick_other(3, Some(9), 5) < 3);
    }

    #[test]
    fn fills_placeholders_and_picks_from_the_pool() {
        for _ in 0..50 {
            let text = say(Lang::Ro, Key::Started, &[("c", "42")]);
            assert!(text.contains("<#42>") && !text.contains("{c}"), "{text}");
            assert!(Key::Started
                .pool(Lang::Ro)
                .iter()
                .any(|v| fill(v, &[("c", "42")]) == text));
        }
        assert_eq!(
            nth(Lang::En, Key::NowSong, 7, &[("s", "A - B")]),
            "Now: A - B"
        );
        assert_eq!(
            plain(Lang::Ro, Key::Started),
            "Am pornit manelele în <#{c}>."
        );
    }

    #[test]
    fn leaving_lines_never_repeat_back_to_back() {
        for key in [
            Key::Stopped,
            Key::AutoLeft,
            Key::MutedLeave,
            Key::Unavailable,
            Key::Kicked,
        ] {
            for lang in Lang::ALL {
                let mut prev = None;
                for _ in 0..200 {
                    let (idx, text) = say_other(lang, key, prev, &[]);
                    assert_ne!(Some(idx), prev, "{key:?}/{lang:?} repeated");
                    assert_eq!(text, key.pool(lang)[idx]);
                    prev = Some(idx);
                }
            }
        }
    }

    #[test]
    fn volume_wording_follows_the_level() {
        assert_eq!(volume_key(1), Key::VolumeLow);
        assert_eq!(volume_key(30), Key::VolumeLow);
        assert_eq!(volume_key(31), Key::VolumeNormal);
        assert_eq!(volume_key(100), Key::VolumeNormal);
        assert_eq!(volume_key(101), Key::VolumeLoud);
        assert_eq!(volume_key(150), Key::VolumeLoud);
    }

    #[test]
    fn romanian_plural_forms() {
        let s = |n| ro_count(n, "server", "servere");
        assert_eq!(s(0), "0 servere");
        assert_eq!(s(1), "1 server");
        assert_eq!(s(2), "2 servere");
        assert_eq!(s(19), "19 servere");
        assert_eq!(s(20), "20 de servere");
        assert_eq!(s(21), "21 de servere");
        assert_eq!(s(100), "100 de servere");
        assert_eq!(s(101), "101 servere");
        assert_eq!(s(119), "119 servere");
        assert_eq!(s(120), "120 de servere");
        assert_eq!(s(1000), "1000 de servere");
        let a = |n| ro_count(n, "ascultător", "ascultători");
        assert_eq!(a(1), "1 ascultător");
        assert_eq!(a(17), "17 ascultători");
        assert_eq!(a(20), "20 de ascultători");
    }
}
