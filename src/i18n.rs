//! Every text the bot shows on Discord, in one place. The bot speaks Romanian only:
//! command names, replies, the Live message, the presence and the leave lines, whatever
//! the language of the user's client or of the server.
//!
//! Tone: the same affectionate manele-TV / club parody as the website
//! (`src/site/landing.html`). No emoji, nobody real is the butt of a joke, and no station
//! is named here: a station name (`{r}`) always comes from `stations.txt`. Error texts say
//! what is wrong and what to do first; the joke comes second.
//!
//! A message is a [`Key`]; each key has a pool of variants and [`say`] picks one at
//! random. Placeholders (`{c}` channel id, `{n}` number, ...) are filled by the caller.

use std::hash::{BuildHasher, Hasher};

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
    NothingPlaying, NothingPlayingHint, StationPicked, Switched, StationUnknown,
    VolumeLow, VolumeNormal, VolumeLoud, VolumeStored, VolumeNotInChannel, VolumeInvalid,
    // Embeds.
    LiveTitle, NowStation, StationOnly, NowLine, Footer, VolumeLabel, JokeDedication,
    AutoLeft, Unavailable, MutedLeave, Kicked,
    HelpTitle, HelpIntro, HelpMenuTitle, HelpMenu, HelpBill, HelpLinksTitle, HelpLinks,
    HelpFooter,
    // Command registration.
    CmdRadio, OptStation, CmdStop, CmdNow, CmdHelp, CmdVolume, OptLevel,
    CmdDedication, OptFor, OptMessage, OptState, StateOn, StateOff,
    CmdRemoveDedication, OptWhich, CmdEffect, OptSound, OptEffectState,
    // Owners: removing a dedication.
    RemoveNotOwner, RemoveInvalid, RemoveDone, RemoveNotFound,
    // User dedications.
    UserDedication, UserDedicationText, PresenceDedication, PresenceDedicationText,
    SitePersonal, Fan,
    DedicationAccepted, DedicationQueued, DedicationsOffHere, DedicationsOffGlobal,
    DedicationNotPlaying, DedicationNotInChannel, DedicationTargetBot, DedicationTargetMissing,
    DedicationUserLimit, DedicationGuildLimit, DedicationQueueFull,
    RejectLink, RejectMention, RejectDigits, RejectHidden, RejectCaps, RejectSpam, RejectWord,
    RejectLength,
    DedicationsTurnedOn, DedicationsTurnedOff, DedicationsNeedPermission,
    DedicationNow, DedicationNowNone, DedicationUsage,
    // Sound effects.
    EffectPlaying, EffectsOffGlobal, EffectsOffHere, EffectNotPlaying, EffectNotInChannel,
    EffectBusy, EffectGuildCooldown, EffectUserCooldown, EffectUnknown, EffectUsage,
    EffectFailed, EffectsTurnedOn, EffectsTurnedOff, EffectsNeedPermission,
    // Server settings (`/setari`).
    CmdSettings, OptJingle, SettingsNeedPermission, SettingsView, SettingOffEverywhere,
    SettingJingleNeedsEffects, JingleTurnedOn, JingleTurnedOff,
}

impl Key {
    /// The variants of this message (never empty).
    pub fn pool(self) -> &'static [&'static str] {
        use Key::*;
        match self {
            GuildOnly => &["Comanda funcționează doar pe un server."],

            Cooldown => &[
                "Prea repede. Mai așteaptă {n}s. Ușor, barosane, că nu e pe fugă.",
                "Mai așteaptă {n}s. Și lăutarii își trag sufletul.",
                "Încă {n}s și se rezolvă. Graba strică dedicația.",
            ],

            NotInVoice => &[
                "Intră mai întâi într-un canal de voce, apoi folosește `/radio`.",
                "Intră pe un canal de voce și scrie iar `/radio`. Nu pot cânta în hol.",
                "Nu ești pe niciun canal de voce. Intră pe unul, apoi `/radio`, și vin cu boxele.",
            ],

            Stage => &[
                "Canalele Stage (<#{c}>) nu sunt suportate încă. Folosește un canal de voce obișnuit.",
            ],

            NoPermission => &[
                "Nu am voie să intru sau să vorbesc în <#{c}>. Am nevoie de permisiunile **Connect** și **Speak**.",
                "Nu mă lasă paza în <#{c}>. Dă-mi permisiunile **Connect** și **Speak** și intru.",
                "Am rămas la ușă la <#{c}>: îmi lipsesc permisiunile **Connect** și **Speak**.",
            ],

            Full => &[
                "Canalul <#{c}> este plin.",
                "Canalul <#{c}> este plin. Nu mai încape nici acordeonul.",
                "<#{c}> e plin ochi. Fă-mi un loc sau mărește limita canalului.",
            ],

            CannotCheck => &[
                "Nu pot verifica acum canalul de voce. Încearcă din nou în câteva secunde.",
            ],

            Started => &[
                "Am pornit manelele în <#{c}>.",
                "Am ajuns în <#{c}>, șefu'. Dă-i volum.",
                "Sunt în <#{c}>. De acum, fără invidie.",
                "S-a dat drumul la muzică în <#{c}>. Valoare.",
            ],

            Moved => &[
                "M-am mutat în <#{c}>.",
                "Am mutat boxele în <#{c}>.",
                "Am venit după tine în <#{c}>. Cheful se ține unde ești tu.",
            ],

            AlreadyPlaying => &[
                "Deja cânt în <#{c}>.",
                "Deja cânt în <#{c}>. Mai tare de atât se cere cu `/volum`.",
                "Sunt deja în <#{c}>, la datorie.",
            ],

            AtCapacity => &[
                "DaVinci FM cântă pe prea multe servere acum. Încearcă din nou puțin mai târziu.",
            ],

            JoinFailed => &["Nu am reușit să intru în canalul de voce. Încearcă din nou."],

            Stopped => &[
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

            NothingPlaying => &["Nu cânt nimic acum."],

            // `{r}`: the station's name, always from stations.txt (never written here).
            StationPicked => &[
                "Cumetria de azi: {r}.",
                "Mergem la cumetria {r}.",
                "Suntem la cumetria {r}. Darul se dă la intrare.",
            ],

            Switched => &[
                "Am schimbat cumetria: acum suntem la {r}.",
                "Gata, ne-am mutat la cumetria {r}. Masa rămâne aceeași.",
                "Ne-am mutat la {r}. Aceeași gașcă, altă cumetrie.",
                "Am luat boxele și am trecut la cumetria {r}. Nașul nici n-a observat.",
            ],

            StationUnknown => &["Nu știu cumetria asta. Alege una din listă."],

            NothingPlayingHint => &[
                "Nu cânt nimic acum. Pornește radioul cu `/radio`.",
                "E liniște aici. Scrie `/radio` și se rezolvă.",
            ],

            VolumeLow => &[
                "Volum {n}%. În șoaptă, să nu audă dușmanii.",
                "Volum {n}%. Manele de bibliotecă.",
                "Volum {n}%. Cât să nu se trezească copilul.",
            ],

            VolumeNormal => &[
                "Volum setat la {n}%.",
                "Volum {n}%. Cât trebuie.",
                "Volum {n}%. Așa zice și nașul că e bine.",
            ],

            VolumeLoud => &[
                "Volum {n}%. Să audă tot cartierul.",
                "Volum {n}%. Peste 100 poate distorsiona, dar la nuntă nu se plânge nimeni.",
                "Volum {n}%. Am deschis și geamurile.",
            ],

            VolumeStored => &[
                "Am notat: volum {n}%. Se aplică data viitoare când pornești radioul cu `/radio`.",
            ],

            VolumeNotInChannel => &[
                "Intră în <#{c}> ca să schimbi volumul. De butoane umblă doar cine e la masă.",
            ],

            VolumeInvalid => &["Volumul trebuie să fie între 1 și 150."],

            LiveTitle => &["DaVinci FM · Live"],
            NowStation => &["Acum la cumetria {r}: {s}"],
            StationOnly => &["Acum la cumetria {r}."],
            NowLine => &[
                "Manele non-stop · LIVE",
                "Manele non-stop, în direct. Titlul nu-l știm, dar e hit.",
                "În direct. Lista de melodii e la lăutari, noi doar dăm volum.",
                "LIVE. Ce se aude e de calitate, ce urmează e surpriză.",
            ],
            Footer => &["/acum · /stop · /volum"],
            VolumeLabel => &["Volum"],

            JokeDedication => &[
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

            AutoLeft => &[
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

            Unavailable => &[
                "Stream indisponibil. Încearcă din nou mai târziu cu `/radio`.",
                "Stream indisponibil: s-a luat curentul la lăutari. Încearcă mai târziu cu `/radio`.",
                "Stream indisponibil momentan. Nu e de la tine. Încearcă mai târziu cu `/radio`.",
                "Stream indisponibil: a căzut semnalul la scenă. Am plecat; încearcă mai târziu cu `/radio`.",
                "Stream indisponibil. Formația e în pauză forțată. Revino mai târziu cu `/radio`.",
            ],

            MutedLeave => &[
                "Mi-ați dat mute de două minute. Am înțeles aluzia, plec cu demnitate.",
                "Mi-ați dat mute. Lăutarul nu cântă cu căluș, la revedere.",
                "Două minute pe mute. Un artist știe când nu e dorit. `/radio` dacă vă răzgândiți.",
                "Am cântat două minute cu microfonul tăiat. Strâng boxele și plec, fără supărare.",
                "Mute de două minute: am priceput. Vă las în liniște. `/radio` când vă e dor.",
                "Două minute de playback fără sunet. Nici la televizor nu se face așa. Am plecat.",
                "Dacă tot sunt pe mute, mă duc să număr banii în altă parte. Pa.",
                "Mi-ați tăiat microfonul. Nu mă supăr, dar nici nu stau. `/radio` când îl dați înapoi.",
            ],

            Kicked => &[
                "M-a scos paza din canal. Am plecat frumos, fără scandal. `/radio` dacă mă mai primiți.",
                "Am fost dat afară de pe canal. Se mai întâmplă și la case mai mari. `/radio` și revin.",
                "Cineva m-a deconectat. Nu întreb cine, nu port pică. `/radio` când e liber.",
                "Am fost condus la ieșire. Boxele rămân calde. `/radio` și o luăm de la capăt.",
            ],

            HelpTitle => &["DaVinci FM · Meniu VIP"],
            HelpIntro => &[
                "Manele non-stop, direct în canalul tău de voce. Se comandă cu slash, direct pe chat.",
            ],
            HelpMenuTitle => &["Lista de prețuri"],
            HelpMenu => &[
                "`/radio` · intră în canalul tău de voce și pornește manelele. Cu `cumetrie` alegi postul; tot așa îl schimbi, fără să ies din canal. Gratis. Valoare inestimabilă.\n\
                 `/stop` · oprește muzica și iese din canal. Doar dacă sună nevasta.\n\
                 `/acum` · ce se aude acum. Ca să știi ce ceri la dedicație.\n\
                 `/volum` · volumul pe server, de la 1 la 150. De la șoaptă la nuntă.\n\
                 `/dedicatie` · o dedicație pentru cineva de pe server, din canalul de voce: alegi din listă sau scrii tu. Una la 2 minute; apare în Live, în statusul botului și pe site. Fără înjurături, fără linkuri, fără reclame. Pentru frați, dușmani și cumnați.\n\
                 `/efect` · un efect sonor peste muzică, din canalul de voce. Muzica se dă mai încet cât ține. Cu pauză între ele, ca la nunțile de calitate.\n\
                 `/ajutor` · meniul ăsta. Pentru cumnatul venit prima oară.",
            ],
            HelpBill => &["Nota de plată: 0 lei. Bacșișul se dă în respect."],
            HelpLinksTitle => &["Linkuri"],
            HelpLinks => &[
                "[Site]({site}) · [Adaugă pe server]({invite}) · [Termeni]({site}/terms) · [Confidențialitate]({site}/privacy)",
            ],
            HelpFooter => &["Botul iese singur când rămâne singur în canal. E băiat educat."],

            CmdRadio => &["Intră în canalul tău de voce și pornește manelele, non-stop"],
            CmdStop => &["Oprește radioul și iese din canalul de voce"],
            OptStation => &["La ce cumetrie mergem? Alege postul."],
            CmdNow => &["Arată cumetria și melodia care se aude acum"],
            CmdHelp => &["Meniul VIP: comenzi și linkuri"],
            CmdVolume => &["Setează volumul pe acest server (1-150, implicit 100)"],
            OptLevel => &["Volumul în procente, de la 1 la 150"],
            CmdDedication => &["Fă o dedicație cuiva de pe server, ca la televizor"],
            OptFor => &["Pentru cine e dedicația"],
            OptMessage => &["Alege din listă sau scrie-ți mesajul (maximum 80 de caractere, fără linkuri)"],
            OptState => &["on sau off: pornește sau oprește dedicațiile pe server (doar adminii)"],
            StateOn => &["on"],
            StateOff => &["off"],
            CmdRemoveDedication => &["Doar proprietarii botului: scoate o dedicație de pe site și din status"],
            OptWhich => &["Dedicația de scos, aleasă din listă (#număr)"],
            CmdEffect => &["Un efect sonor peste muzică, pentru tot canalul"],
            OptSound => &["Sunetul, ales din listă"],
            OptEffectState => &["on sau off: pornește sau oprește efectele pe server (doar adminii)"],

            RemoveNotOwner => &["Comanda e rezervată proprietarilor botului."],
            RemoveInvalid => &["Alege dedicația din listă: numărul ei, de forma #123."],
            RemoveDone => &["Dedicația #{n} a fost scoasă de pe site, din status și din Live."],
            RemoveNotFound => &["Nu găsesc dedicația #{n}, sau a fost scoasă deja."],

            UserDedication => &["Dedicație de la {a} pentru {t}: {m}"],
            UserDedicationText => &["Dedicație de la {a} pentru {t}: „{x}”"],
            // Global presence: sanitized names, and the message when it fits.
            PresenceDedication => &["Dedicație pentru {t} de la {a}"],
            PresenceDedicationText => &["Dedicație pentru {t} de la {a}: {x}"],
            // Website line for a personal message kept in its server
            // (`DEDICATIONS_PUBLIC_TEXT=0`).
            SitePersonal => &["o dedicație cu mesaj personal, citit doar la masa lor"],
            Fan => &["un fan"],

            DedicationAccepted => &[
                "Dedicația ta e pe ecran. Valoare.",
                "S-a dat dedicația. Să audă tot canalul.",
                "Am anunțat-o la microfon. Respect.",
            ],
            DedicationQueued => &[
                "Am notat dedicația. Mai sunt {n} înaintea ta, intră la rând.",
            ],
            DedicationsOffHere => &[
                "Dedicațiile sunt oprite pe acest server. Un admin le poate porni cu `/dedicatie stare:on`.",
            ],
            DedicationsOffGlobal => &["Dedicațiile sunt oprite momentan."],
            DedicationNotPlaying => &[
                "Dedicațiile se dau doar când cântă radioul. Pornește-l cu `/radio`.",
            ],
            DedicationNotInChannel => &[
                "Intră în <#{c}> ca să dai o dedicație. Se strigă de la masă, nu din parcare.",
            ],
            DedicationNow => &["La microfon acum, pe acest server:
{d}"],
            DedicationNowNone => &[
                "Acum nu se citește nicio dedicație aici. Fă tu una: `/dedicatie pentru:@cineva mesaj:...`",
            ],
            DedicationUsage => &[
                "Pentru dedicație trebuie și `pentru`, și `mesaj`. Doar `/dedicatie` simplu îți arată ce se citește acum.",
            ],
            DedicationTargetBot => &[
                "Dedicațiile sunt pentru oameni, nu pentru boți. Alege un membru al serverului.",
            ],
            DedicationTargetMissing => &[
                "Nu găsesc persoana pe acest server. Alege un membru de aici.",
            ],
            DedicationUserLimit => &[
                "O dedicație la două minute de persoană. Mai așteaptă {n}s, să apuce și alții.",
            ],
            DedicationGuildLimit => &[
                "Prea multe dedicații pe server în ultimele zece minute. Încearcă puțin mai târziu.",
            ],
            DedicationQueueFull => &[
                "Sunt deja cinci dedicații la rând. Încearcă din nou după ce se mai citesc din ele.",
            ],
            RejectLink => &[
                "Mesajul nu a fost primit: are linkuri, adrese de site sau nume de rețele. Scoate-le și trimite din nou. Reclama se plătește separat, la patron.",
            ],
            RejectMention => &[
                "Mesajul nu poate avea @ sau #. Scrie doar cuvinte, persoana o alegi la `pentru`.",
            ],
            RejectDigits => &[
                "Mesajul nu poate avea numere lungi, de exemplu de telefon. Scoate cifrele și trimite din nou. Numărul se dă la masă, nu la microfon.",
            ],
            RejectHidden => &[
                "Mesajul are caractere pe care nu le pot citi la microfon (emoji, alte alfabete sau caractere invizibile). Scrie-l din nou cu litere, cifre și semne obișnuite.",
            ],
            RejectCaps => &[
                "Prea multe majuscule. Scrie mesajul cu litere mici, se aude și așa.",
            ],
            RejectSpam => &[
                "Prea multe litere sau cuvinte repetate. Scrie mesajul normal și trimite din nou. Ecoul îl face boxa, nu tu.",
            ],
            RejectWord => &[
                "Mesajul nu a fost primit: are cuvinte care nu se spun la microfon. Scrie-l mai frumos sau alege un mesaj din listă. Aici e local de familie, nu parcare de la mall.",
            ],
            RejectLength => &[
                "Mesajul trebuie să aibă între 1 și 80 de caractere. Scurtează-l sau alege unul din listă. Dedicația bună e scurtă și la obiect.",
            ],
            DedicationsTurnedOn => &["Dedicațiile sunt pornite pe acest server."],
            DedicationsTurnedOff => &["Dedicațiile sunt oprite pe acest server. Cele aflate la rând au fost șterse."],
            DedicationsNeedPermission => &["Doar cine are permisiunea Manage Server poate porni sau opri dedicațiile. Cere unui administrator."],

            // Public reply: `{t}` the server's table number, `{e}` the effect's label.
            EffectPlaying => &[
                "Masa {t} a cerut: «{e}». Lăutarii execută.",
                "La cererea mesei {t}: «{e}». Plătit cash, servit pe loc.",
                "Masa {t} a dat comanda: «{e}». Muzica se dă mai încet, vorbește artistul.",
                "Din partea mesei {t}: «{e}». Să se audă până la bar.",
                "Masa {t} a trimis la scenă: «{e}». Respect pentru alegere.",
            ],
            EffectsOffGlobal => &["Efectele sonore sunt oprite momentan."],
            EffectsOffHere => &[
                "Efectele sonore sunt oprite pe acest server. Un admin le poate porni cu `/efect stare:on`.",
            ],
            EffectNotPlaying => &[
                "Efectele se dau doar peste muzică. Pornește radioul cu `/radio`, apoi `/efect`.",
            ],
            EffectNotInChannel => &[
                "Intră în <#{c}> ca să dai un efect. Se comandă de la masă, nu de la garderobă.",
            ],
            EffectBusy => &[
                "Se aude deja un efect. Așteaptă să se termine, nici lăutarii nu cântă două deodată.",
                "Un efect pe rând. Lasă-l pe ăsta să se termine, apoi comanzi tu.",
            ],
            EffectGuildCooldown => &[
                "Efectele au nevoie de pauză. Mai așteaptă {n}s pe acest server, să-și tragă sufletul boxele.",
                "Încă {n}s până la următorul efect pe server. Lăutarul schimbă corzile.",
                "Mai așteaptă {n}s. Efectul bun se dă rar, ca bacșișul mare.",
            ],
            EffectUserCooldown => &[
                "Ai dat un efect adineauri. Mai așteaptă {n}s, să comande și alții.",
                "Mai așteaptă {n}s până la următorul tău efect. Nu e totul pe banii tăi.",
            ],
            EffectUnknown => &["Nu știu sunetul ăsta. Alege unul din listă."],
            EffectUsage => &["Alege un sunet din listă: `/efect sunet:...`"],
            EffectFailed => &["Nu am reușit să pornesc efectul. Încearcă din nou."],
            EffectsTurnedOn => &["Efectele sonore sunt pornite pe acest server."],
            EffectsTurnedOff => &["Efectele sonore sunt oprite pe acest server."],
            EffectsNeedPermission => &["Doar cine are permisiunea Manage Server poate porni sau opri efectele. Roagă un administrator."],

            CmdSettings => &["Setările serverului: ce e pornit și ce e oprit (doar adminii)"],
            OptJingle => &["on sau off: cântecelul «Cumetrie schimbată» când schimbi postul"],
            SettingsNeedPermission => &[
                "Doar adminii serverului pot umbla la setări. Patronul hotărăște, nu clientul de la masă.",
            ],
            // `{j}` jingle, `{e}` effects, `{d}` dedications: each one of `on`, `off`,
            // [`SettingOffEverywhere`] or (jingle) [`SettingJingleNeedsEffects`].
            SettingsView => &["Setările serverului:
· Cântecelul «Cumetrie schimbată» când schimbi postul: {j}
· Efecte sonore (`/efect`): {e}
· Dedicații (`/dedicatie`): {d}
· Volum: {n}%
Se schimbă cu `/setari jingle:`, `/efect stare:`, `/dedicatie stare:` și `/volum`."],
            SettingOffEverywhere => &["off pe toate serverele, momentan"],
            SettingJingleNeedsEffects => &["on, dar se aude doar cu efectele pornite"],
            JingleTurnedOn => &[
                "Cântecelul «Cumetrie schimbată» e pornit pe acest server: se aude când schimbi postul cu `/radio cumetrie:`.",
            ],
            JingleTurnedOff => &[
                "Cântecelul «Cumetrie schimbată» e oprit pe acest server. Postul se schimbă în liniște.",
            ],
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

/// One random variant of `key`, with `{name}` placeholders filled from `args`.
pub fn say(key: Key, args: &[(&str, &str)]) -> String {
    let pool = key.pool();
    fill(pool[pick_other(pool.len(), None, random())], args)
}

/// A random variant of `key` other than variant `prev`: `(index, text)`.
/// Callers remember the index so the same line never comes twice in a row.
pub fn say_other(key: Key, prev: Option<usize>, args: &[(&str, &str)]) -> (usize, String) {
    let pool = key.pool();
    let idx = pick_other(pool.len(), prev, random());
    (idx, fill(pool[idx], args))
}

/// Variant `idx` (wrapping) of `key`: for lines which stay put until rotated.
pub fn nth(key: Key, idx: usize, args: &[(&str, &str)]) -> String {
    let pool = key.pool();
    fill(pool[idx % pool.len()], args)
}

/// The first variant: the plain wording (command descriptions, labels).
pub fn plain(key: Key) -> &'static str {
    key.pool()[0]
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

/// Rotating status lines.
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

/// A house dedication line, suggested while typing `/dedicatie mesaj:`. A message equal
/// to one of these (see `dedication::Message`) may be shown outside its server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset(pub &'static str);

impl Preset {
    pub fn text(&self) -> &'static str {
        self.0
    }
}

pub const PRESETS: &[Preset] = &[
    Preset("să-ți meargă bine, valoare"),
    Preset("pentru dușmani, să moară de ciudă"),
    Preset("că ești fratele meu"),
    Preset("să te țină norocul și semnalul"),
    Preset("cu respect, de la suflet"),
    Preset("la mulți ani, să ne trăiești"),
    Preset("pentru nașul, că fără el nu se face"),
    Preset("că mi-e dor de tine, vino pe canal"),
    Preset("să ai bani cât ai prieteni"),
    Preset("pentru toată gașca, să fim sănătoși"),
    Preset("să dansezi până dimineața"),
    Preset("pentru șeful, că el plătește"),
    Preset("cu drag, pentru sufletul meu"),
    Preset("să o ai în ciorbă, văruleee"),
];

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
            for v in key.pool() {
                all.push((format!("{key:?}"), *v));
            }
        }
        for (kind, line) in PRESENCE {
            all.push((format!("presence {kind:?}"), *line));
        }
        for p in PRESETS {
            all.push(("preset".to_owned(), p.text()));
        }
        all
    }

    #[test]
    fn every_message_has_variants() {
        for key in Key::ALL {
            let pool = key.pool();
            assert!(!pool.is_empty(), "{key:?} has no variant");
            for v in pool {
                assert!(!v.trim().is_empty(), "{key:?} empty variant");
            }
            // A placeholder used by one variant is used by all of them.
            for name in [
                "{c}", "{n}", "{s}", "{r}", "{a}", "{t}", "{m}", "{x}", "{e}", "{site}",
            ] {
                if pool.iter().any(|v| v.contains(name)) {
                    assert!(
                        pool.iter().all(|v| v.contains(name)),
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
            (EffectPlaying, 4, 6),
            (EffectGuildCooldown, 2, 4),
            // Leaving has the biggest pools.
            (Stopped, 8, 10),
            (AutoLeft, 8, 10),
            (MutedLeave, 8, 10),
            (Unavailable, 5, 6),
            (Kicked, 4, 5),
            (StationPicked, 3, 5),
            (Switched, 3, 5),
        ] {
            let n = key.pool().len();
            assert!((min..=max).contains(&n), "{key:?}: {n} variants");
            let mut unique = key.pool().to_vec();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), n, "{key:?}: duplicate variant");
        }
        assert!(JokeDedication.pool().len() >= 8);
    }

    #[test]
    fn romanian_only_no_english_left() {
        // Words which only show up in English sentences ("are" is Romanian too).
        const ENGLISH: &[&str] = &[
            "the",
            "you",
            "your",
            "is",
            "and",
            "with",
            "not",
            "for",
            "this",
            "to",
            "please",
            "now",
            "here",
            "only",
            "join",
            "volume",
            "dedication",
            "help",
            "of",
            "in",
        ];
        for (what, text) in all_copy() {
            let lower = text.to_lowercase();
            for word in lower.split(|c: char| !c.is_alphanumeric()) {
                assert!(
                    !ENGLISH.contains(&word),
                    "English word {word:?} in {what}: {text}"
                );
            }
            assert!(
                !lower.contains("/now")
                    && !lower.contains("/help")
                    && !lower.contains("/volume")
                    && !lower.contains("/dedication`")
                    && !lower.contains("/dedications"),
                "English command name in {what}: {text}"
            );
        }
        // Every reply pool has Romanian in it (diacritics or common Romanian words).
        for key in Key::ALL {
            for v in key.pool() {
                let lower = v.to_lowercase();
                let romanian = lower.chars().any(|c| "ăâîșț".contains(c))
                    || [
                        "de", "pe", "la", "un", "nu", "cu", "am", "este", "gata", "canalul",
                        "volum", "acum", "live", "meniu", "linkuri", "pornite", "oprite",
                        // the owner asked for on/off as the switch values
                        "on", "off",
                    ]
                    .iter()
                    .any(|w| lower.split(|c: char| !c.is_alphanumeric()).any(|t| t == *w));
                assert!(romanian, "{key:?} does not read Romanian: {v}");
            }
        }
    }

    #[test]
    fn no_emoji_and_no_station_name_anywhere() {
        for (what, text) in all_copy() {
            assert!(!has_emoji(text), "emoji in {what}: {text}");
            // Station names come from stations.txt only.
            assert_eq!(
                crate::station::named_in(text),
                None,
                "station named in {what}: {text}"
            );
        }
        assert!(has_emoji("x \u{1F600}") && has_emoji("\u{2764}") && !has_emoji("ăâîșț · „”…"));
    }

    #[test]
    fn errors_say_what_to_do() {
        for v in Key::NotInVoice.pool() {
            assert!(v.contains("`/radio`"), "{v}");
        }
        for v in Key::NoPermission.pool() {
            assert!(v.contains("**Connect**") && v.contains("**Speak**"), "{v}");
        }
        for v in Key::Unavailable.pool() {
            assert!(v.contains("`/radio`"), "{v}");
        }
        for v in Key::Cooldown.pool() {
            assert!(v.contains("{n}s"), "{v}");
        }
        // A refused dedication message says what to change first, then the joke.
        use Key::*;
        for key in [
            RejectLink,
            RejectMention,
            RejectDigits,
            RejectHidden,
            RejectCaps,
            RejectSpam,
            RejectWord,
            RejectLength,
        ] {
            for v in key.pool() {
                assert!(v.starts_with("Mesajul") || v.starts_with("Prea"), "{v}");
                assert!(v.chars().count() <= 200, "{v}");
            }
        }
        assert!(plain(RejectLength).contains("80"));
        // Effect refusals: the seconds left, the channel, or how to get going.
        for key in [EffectGuildCooldown, EffectUserCooldown] {
            for v in key.pool() {
                assert!(v.contains("{n}s"), "{v}");
            }
        }
        for v in EffectNotPlaying.pool() {
            assert!(v.contains("`/radio`"), "{v}");
        }
        for v in EffectNotInChannel.pool() {
            assert!(v.contains("<#{c}>"), "{v}");
        }
        for v in EffectPlaying.pool() {
            assert!(v.contains("{t}") && v.contains("«{e}»"), "{v}");
        }
        assert!(plain(EffectsOffHere).contains("`/efect stare:on`"));
    }

    #[test]
    fn discord_limits_hold() {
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
            Key::OptState,
            Key::CmdRemoveDedication,
            Key::OptWhich,
            Key::CmdEffect,
            Key::OptSound,
            Key::OptEffectState,
            Key::OptStation,
            Key::CmdSettings,
            Key::OptJingle,
        ] {
            let n = plain(key).chars().count();
            assert!((1..=100).contains(&n), "{key:?}: {n} chars");
        }
        assert!(plain(Key::HelpMenu).chars().count() <= 1024);
        assert!((10..=25).contains(&PRESETS.len()));
        for p in PRESETS {
            // Autocomplete choice names and values: 100 at most; the option takes 80.
            assert!((1..=80).contains(&p.text().chars().count()), "{}", p.text());
        }
        let mut texts: Vec<&str> = PRESETS.iter().map(Preset::text).collect();
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(texts.len(), PRESETS.len(), "duplicate preset");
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
            let text = say(Key::Started, &[("c", "42")]);
            assert!(text.contains("<#42>") && !text.contains("{c}"), "{text}");
            assert!(Key::Started
                .pool()
                .iter()
                .any(|v| fill(v, &[("c", "42")]) == text));
        }
        assert_eq!(
            nth(Key::NowStation, 7, &[("r", "R"), ("s", "A - B")]),
            "Acum la cumetria R: A - B"
        );
        assert_eq!(plain(Key::Started), "Am pornit manelele în <#{c}>.");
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
            let mut prev = None;
            for _ in 0..200 {
                let (idx, text) = say_other(key, prev, &[]);
                assert_ne!(Some(idx), prev, "{key:?} repeated");
                assert_eq!(text, key.pool()[idx]);
                prev = Some(idx);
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
