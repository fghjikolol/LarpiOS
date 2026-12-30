// SPDX-License-Identifier: MIT
//! One UI's own mobile data line: the SIM, whether its data may run, and the APN. Android's telephony service can be
//! asked only until One UI stops, so `oneios-tool phone sim data-line` writes the line down for the session
//! ([`DataLine::to_text`]) and xnuhost reads it back ([`DataLine::from_text`]). Nothing here names the SIM or its owner.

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataLine {
    /// 1 or 2, as the modem and `cell-slot=` count them
    pub slot: u8,
    pub data: Data,
    /// The APN that One UI's data call uses, when it told
    pub apn: Option<String>,
}

/// An APN network identifier: dot-separated names of letters, digits and inner hyphens (the rule of pdn.c).
fn apn(value: &str) -> Option<String> {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    (value.len() <= 100 && value.split('.').all(label)).then(|| value.to_owned())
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
        let apn = rows.lines().find_map(|row| row.trim().strip_prefix("Row: ")?.split_once(" apn=")).map(|(_, v)| v);
        Some(DataLine { slot: index as u8 + 1, data, apn: apn.and_then(|v| self::apn(v.trim())) })
    }

    pub fn to_text(&self) -> String {
        let apn = self.apn.as_deref().map(|apn| format!("apn={apn}\n")).unwrap_or_default();
        format!("slot={}\ndata={}\n{apn}", self.slot, self.data.key())
    }

    pub fn from_text(text: &str) -> Option<Self> {
        let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='));
        let slot = match value("slot")? {
            "1" => 1,
            "2" => 2,
            _ => return None,
        };
        let data = [Data::On, Data::Off, Data::Roaming].into_iter().find(|d| Some(d.key()) == value("data"))?;
        Some(DataLine { slot, data, apn: value("apn").and_then(self::apn) })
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
        let expected = DataLine { slot: 2, data: Data::On, apn: Some("v-internet".into()) };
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
        let apn = |rows: &str| line(ISUB, "", "", None, rows).unwrap().apn;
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
    fn the_session_reads_back_what_was_written() {
        for data in [Data::On, Data::Off, Data::Roaming] {
            for apn in [None, Some("m3-world".to_owned())] {
                let line = DataLine { slot: 1, data, apn };
                assert_eq!(DataLine::from_text(&line.to_text()).as_ref(), Some(&line));
            }
        }
        for bad in ["", "slot=3\ndata=on\n", "slot=0\ndata=on\n", "slot=1\n", "data=on\n", "slot=1\ndata=maybe\n"] {
            assert_eq!(DataLine::from_text(bad), None, "{bad:?}");
        }
        assert_eq!(DataLine::from_text("slot=1\ndata=on\napn=a b\n").unwrap().apn, None);
        assert_eq!(
            DataLine::from_text("slot=1\ndata=off\n").unwrap().summary(),
            "SIM 1, mobile data off (mobile data is off in One UI), APN unknown"
        );
    }
}
