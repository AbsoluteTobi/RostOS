//! Netzwerkkarten hinter einer Schnittstelle (Intel e1000, Realtek RTL8168)

use crate::e1000::{E1000, FRAME_BUF};
use crate::pci::Device;
use crate::rtl8168::Rtl8168;

pub enum Nic {
    Intel(E1000),
    Realtek(Rtl8168),
}

impl Nic {
    /// Alle unterstuetzten Netzwerkkarten
    pub fn init_all(devs: &[Device]) -> alloc::vec::Vec<Nic> {
        let mut v = alloc::vec::Vec::new();
        if let Some(n) = E1000::init(devs) { v.push(Nic::Intel(n)); }
        for n in Rtl8168::init_all(devs) { v.push(Nic::Realtek(n)); }
        v
    }
    pub fn mac(&self) -> [u8; 6] { match self { Nic::Intel(n) => n.mac, Nic::Realtek(n) => n.mac } }
    pub fn model(&self) -> &'static str { match self { Nic::Intel(n) => n.model, Nic::Realtek(n) => n.model } }
    pub fn sent(&self) -> u64 { match self { Nic::Intel(n) => n.sent, Nic::Realtek(n) => n.sent } }
    pub fn received(&self) -> u64 { match self { Nic::Intel(n) => n.received, Nic::Realtek(n) => n.received } }
    pub fn link_up(&self) -> bool { match self { Nic::Intel(n) => n.link_up(), Nic::Realtek(n) => n.link_up() } }
    pub fn speed(&self) -> u32 { match self { Nic::Intel(n) => n.speed(), Nic::Realtek(n) => n.speed() } }
    pub fn send(&mut self, f: &[u8]) { match self { Nic::Intel(n) => n.send(f), Nic::Realtek(n) => n.send(f) } }
    pub fn recv(&mut self, out: &mut [u8; FRAME_BUF]) -> Option<usize> {
        match self { Nic::Intel(n) => n.recv(out), Nic::Realtek(n) => n.recv(out) }
    }
}
