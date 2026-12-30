// SPDX-License-Identifier: MIT
//! One UI's own mobile data line: the SIM, whether its data may run, and the APN with its login. Android's telephony
//! service can be asked only until One UI stops, so `oneios-tool phone sim data-line` writes the line down for the session
//! ([`DataLine::to_text`]) and xnuhost reads it back ([`DataLine::from_text`]). Nothing here names the SIM or its owner,
//! and neither the APN nor its login is printed anywhere else.

use crate::isub::Subs;
use crate::props::Props;
use crate::registry::{DataState, Registry};

/// Whether One UI lets the line carry data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Data {
    On,
    /// the mobile data switch is off
    Off,
    /// abroad, and data roaming is off
    Roaming,
}

impl Data {
    fn key(self) -> &'static str {
        match self {
            Data::On => "on",
            Data::Off => "off",
            Data::Roaming => "roaming-off",
        }
    }

    /// What it means for iOS, for a log line.
    pub fn words(self) -> &'static str {
        match self {
            Data::On => "on",
            Data::Off => "off (mobile data is off in One UI)",
            Data::Roaming => "off (roaming, and data roaming is off in One UI)",
        }
    }
}

/// The user name and password of an APN, on most networks the same for everybody.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    /// 1 PAP, 2 CHAP, 3 either: Android's `authtype` and the modem's bits alike
    pub auth: u8,
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Login")
    }
}

impl Login {
    /// Android asks for no login with `authtype` 0, and for either kind when only a user name is there (-1).
    fn new(auth: &str, user: &str, password: &str) -> Option<Self> {
        let text = |v: &str| (v.len() < 128 && !v.chars().any(char::is_control)).then(|| v.to_owned());
        let auth = match auth.trim() {
            "1" => 1,
            "2" => 2,
            "3" | "-1" => 3,
            _ => return None,
        };
        let known = !user.is_empty() && user != "NULL";
        known.then_some(Login {
            auth,
            user: text(user)?,
            password: text(if password == "NULL" { "" } else { password })?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Apn {
    pub name: String,
    pub login: Option<Login>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataLine {
    /// 1 or 2, as the modem and `cell-slot=` count them
    pub slot: u8,
    pub data: Data,
    /// The APN that One UI's data call uses, when it told
    pub apn: Option<Apn>,
}

/// An APN network identifier: dot-separated names of letters, digits and inner hyphens (the rule of pdn.c).
fn is_apn(value: &str) -> bool {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    value.len() <= 100 && value.split('.').all(label)
}

impl Apn {
    /// The first row of `content query ... --projection apn:user:password:authtype`, or of `--projection apn`.
    fn from_rows(rows: &str) -> Option<Self> {
        let first = |row: &str| Some(row.trim_start().strip_prefix("Row: ")?.split_once(" apn=")?.1.to_owned());
        let row = rows.lines().find_map(first)?;
        let (name, rest) = row.split_once(", user=").unwrap_or((row.trim(), ""));
        let login = rest.rsplit_once(", authtype=").and_then(|(rest, auth)| {
            let (user, password) = rest.split_once(", password=")?;
            Login::new(auth, user, password)
        });
        is_apn(name).then(|| Apn { name: name.to_owned(), login })
    }
}

impl DataLine {
    /// `setting`: `settings get global mobile_data` of that SIM. `rows`: `content query` of its preferred APN.
    /// None when One UI names no data SIM. Data is off only when nothing says otherwise: a call that is up, the setting
    /// or the registry's own copy of it.
    pub fn from_one_ui(
        subs: &Subs,
        registry: &Registry,
        props: &Props,
        setting: Option<bool>,
        rows: &str,
    ) -> Option<Self> {
        let id = subs.default_data_sub.filter(|&id| id >= 0)?;
        let sub = subs.active.iter().find(|sub| sub.id == id)?;
        let index = usize::try_from(sub.slot).ok().filter(|&index| index < 2)?;
        let phone = registry.slots.iter().find(|slot| slot.phone_id as usize == index);
        let data = if phone.is_some_and(|phone| phone.data_state == DataState::Connected) {
            Data::On
        } else if setting == Some(false) && phone.is_none_or(|phone| !phone.user_data_on) {
            Data::Off
        } else if !sub.data_roaming && props.roaming.get(index) == Some(&true) {
            Data::Roaming
        } else {
            Data::On
        };
        Some(DataLine { slot: index as u8 + 1, data, apn: Apn::from_rows(rows) })
    }

    pub fn to_text(&self) -> String {
        let mut text = format!("slot={}\ndata={}\n", self.slot, self.data.key());
        if let Some(apn) = &self.apn {
            text += &format!("apn={}\n", apn.name);
            if let Some(Login { auth, user, password }) = &apn.login {
                text += &format!("auth={auth}\nuser={user}\npassword={password}\n");
            }
        }
        text
    }

    pub fn from_text(text: &str) -> Option<Self> {
        let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='));
        let slot = match value("slot")? {
            "1" => 1,
            "2" => 2,
            _ => return None,
        };
        let data = [Data::On, Data::Off, Data::Roaming].into_iter().find(|d| Some(d.key()) == value("data"))?;
        let login = value("auth").and_then(|auth| Login::new(auth, value("user")?, value("password")?));
        let apn = value("apn").filter(|name| is_apn(name)).map(|name| Apn { name: name.to_owned(), login });
        Some(DataLine { slot, data, apn })
    }

    /// One line without the APN's name.
    pub fn summary(&self) -> String {
        let apn = if self.apn.is_some() { "" } else { ", APN unknown" };
        format!("SIM {}, mobile data {}{apn}", self.slot, self.data.words())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISUB: &str = "defaultDataSubId=7\nActive subscriptions:\n\
        \x20 [SubscriptionInfoInternal: id=4 iccId=89[****] simSlotIndex=0 isEmbedded=0 dataRoaming=1 mcc=452]\n\
        \x20 [SubscriptionInfoInternal: id=7 iccId=89[****] simSlotIndex=1 isEmbedded=1 dataRoaming=0 mcc=452]\n\
        All subscriptions:\n";
    const APN: &str = "Row: 0 apn=v-internet\n";

    fn registry(second: &str) -> Registry {
        Registry::parse(&format!(
            "  Phone Id=0\n    mUserMobileDataState= false\n    mDataConnectionState=0\n  Phone Id=1\n{second}  mRadioPowerState=1\n"
        ))
    }

    fn line(isub: &str, second: &str, roaming: &str, setting: Option<bool>, rows: &str) -> Option<DataLine> {
        let props = Props::from_getprop(&format!("[gsm.operator.isroaming]: [{roaming}]\n"));
        DataLine::from_one_ui(&Subs::parse(isub), &registry(second), &props, setting, rows)
    }

    #[test]
    fn follows_the_data_sim_of_one_ui() {
        let on = "    mUserMobileDataState= true\n    mDataConnectionState=0\n";
        let expected = DataLine { slot: 2, data: Data::On, apn: Some(Apn { name: "v-internet".into(), login: None }) };
        assert_eq!(line(ISUB, on, "false,false", Some(true), APN), Some(expected.clone()));
        assert_eq!(expected.to_text(), "slot=2\ndata=on\napn=v-internet\n");
        assert_eq!(expected.summary(), "SIM 2, mobile data on");
        // The other SIM's roaming and its own switch say nothing about this one.
        assert_eq!(line(ISUB, on, "true,false", None, APN), Some(expected));
        let first = ISUB.replace("defaultDataSubId=7", "defaultDataSubId=4");
        assert_eq!(line(&first, on, "false,false", Some(true), APN).unwrap().slot, 1);
        // No data SIM, one that is not in the phone, and no answer at all.
        for id in ["-1", "9"] {
            let none = ISUB.replace("defaultDataSubId=7", &format!("defaultDataSubId={id}"));
            assert_eq!(line(&none, on, "", Some(true), APN), None);
        }
        assert_eq!(line("", "", "", None, ""), None);
    }

    #[test]
    fn data_is_off_only_when_nothing_says_otherwise() {
        let data = |second: &str, roaming: &str, setting| line(ISUB, second, roaming, setting, APN).unwrap().data;
        let switch =
            |on: bool, state: u8| format!("    mUserMobileDataState= {on}\n    mDataConnectionState={state}\n");
        assert_eq!(data(&switch(false, 0), "false,false", Some(false)), Data::Off);
        assert_eq!(data("", "false,false", Some(false)), Data::Off);
        // The registry may never have been told, and the setting may belong to another SIM.
        assert_eq!(data(&switch(false, 0), "false,false", Some(true)), Data::On);
        assert_eq!(data(&switch(false, 0), "false,false", None), Data::On);
        assert_eq!(data(&switch(true, 0), "false,false", Some(false)), Data::On);
        assert_eq!(data(&switch(false, 2), "false,true", Some(false)), Data::On);
        // Abroad, One UI runs data only with data roaming on (SIM 1 here).
        assert_eq!(data(&switch(true, 0), "true,true", Some(true)), Data::Roaming);
        let allowed = ISUB.replace("defaultDataSubId=7", "defaultDataSubId=4");
        assert_eq!(line(&allowed, "", "true,true", Some(true), APN).unwrap().data, Data::On);
    }

    #[test]
    fn an_apn_is_a_network_name_or_nothing() {
        let apn = |rows: &str| line(ISUB, "", "", None, rows).unwrap().apn.map(|apn| apn.name);
        assert_eq!(apn("Row: 0 apn=internet.mts.ru\nRow: 1 apn=other\n").as_deref(), Some("internet.mts.ru"));
        let long = format!("Row: 0 apn={}", "a".repeat(64));
        for bad in [
            "",
            "No result found.\n",
            "Row: 0 apn=\n",
            "Row: 0 apn=NULL x\n",
            "Row: 0 apn=a..b\n",
            "Row: 0 apn=-a\n",
            &long,
        ] {
            assert_eq!(apn(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_login_follows_androids_rule_and_is_never_printed() {
        let login = |rest: &str| {
            let line = line(ISUB, "", "", None, &format!("Row: 0 apn=m3-world{rest}\n")).unwrap();
            let apn = line.apn.clone().unwrap();
            assert_eq!(apn.name, "m3-world", "{rest}");
            assert_eq!(DataLine::from_text(&line.to_text()), Some(line.clone()));
            assert!(!format!("{line:?} {}", line.summary()).contains("pass, word"));
            apn.login.map(|l| (l.auth, l.user, l.password))
        };
        let some = |auth, user: &str, password: &str| Some((auth, user.to_owned(), password.to_owned()));
        assert_eq!(login(", user=mms, password=pass, word, authtype=1"), some(1, "mms", "pass, word"));
        assert_eq!(login(", user=mms, password=NULL, authtype=-1"), some(3, "mms", ""));
        for none in [
            "",
            ", user=NULL, password=NULL, authtype=-1",
            ", user=, password=, authtype=3",
            ", user=mms, password=mms, authtype=0",
            ", user=mms, password=mms, authtype=NULL",
            ", user=mms",
        ] {
            assert_eq!(login(none), None, "{none}");
        }
    }

    #[test]
    fn the_session_reads_back_what_was_written() {
        for data in [Data::On, Data::Off, Data::Roaming] {
            for apn in [None, Some(Apn { name: "m3-world".into(), login: None })] {
                let line = DataLine { slot: 1, data, apn };
                assert_eq!(DataLine::from_text(&line.to_text()).as_ref(), Some(&line));
            }
        }
        for bad in ["", "slot=3\ndata=on\n", "slot=0\ndata=on\n", "slot=1\n", "data=on\n", "slot=1\ndata=maybe\n"] {
            assert_eq!(DataLine::from_text(bad), None, "{bad:?}");
        }
        assert_eq!(DataLine::from_text("slot=1\ndata=on\napn=a b\nauth=1\nuser=u\npassword=p\n").unwrap().apn, None);
        let off = DataLine::from_text("slot=1\ndata=off\n").unwrap();
        assert_eq!(off.summary(), "SIM 1, mobile data off (mobile data is off in One UI), APN unknown");
    }
}
