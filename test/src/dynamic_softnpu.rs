use crate::packet;
use colored::Colorize;
use p4rs::packet_in;
use rand::Rng;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::spawn;
use std::collections::HashMap;
use xfr::{ring, FrameBuffer, RingConsumer, RingProducer};
use pnet::packet::ip::IpNextHeaderProtocols;

#[usdt::provider]
mod softnpu_runtime_provider {
    fn resubmit(_: u16) {}
    fn resubmit_hops_exceeded(_: u16) {}
    fn resubmit_no_program(_: u16) {}
}

pub fn do_expect_frames(
    name: &str,
    phy: &Arc<OuterPhy<RING, FBUF, MTU>>,
    expected: &[RxFrame],
    dmac: Option<[u8; 6]>,
) {
    let n = expected.len();
    let mut frames = Vec::new();
    loop {
        let fs = phy.recv();
        frames.extend_from_slice(&fs);
        // TODO this is not a great interface, if frames.len() > n, we should do
        // something besides hang forever.
        if frames.len() == n {
            break;
        }
    }
    for i in 0..n {
        let payload = match frames[i].ethertype {
            0x0901 => {
                let mut payload = &frames[i].payload[..];
                let et = u16::from_be_bytes([payload[5], payload[6]]);
                payload = &payload[23..];
                if et == 0x86dd {
                    payload = &payload[40..];
                }
                if et == 0x0800 {
                    let ip_protocol = payload[9];
                    payload = &payload[20..];
                    if ip_protocol == 17 {
                        let dst_port = u16::from_be_bytes([payload[2], payload[3]]);
                        payload = &payload[8..];
                        if dst_port == 6081 {
                            payload = &payload[8..];
                            payload = &payload[14..];
                        }
                    }
                }
                payload
            }
            0x86dd => &frames[i].payload[40..],
            0x0800 => {
                let mut payload = &frames[i].payload[..];
                let ip_protocol = payload[9];
                payload = &payload[20..];
                if ip_protocol == 17 {
                    let dst_port = u16::from_be_bytes([payload[2], payload[3]]);
                    payload = &payload[8..];
                    if dst_port == 6081 {
                        payload = &payload[8..];
                        payload = &payload[14..];
                    }
                }
                payload
            }
            _ => &frames[i].payload[..],
        };
        let m = String::from_utf8_lossy(payload).to_string();
        println!("[{}] {}", name.magenta(), m.dimmed());
        assert_eq!(frames[i].src, expected[i].src, "src");
        if let Some(d) = dmac {
            assert_eq!(frames[i].dst, d, "dst");
        }
        assert_eq!(frames[i].ethertype, expected[i].ethertype, "ethertype");
        assert_eq!(payload, expected[i].payload, "payload");
    }
}

#[macro_export]
macro_rules! dynamic_expect_frames {
    ($phy:expr, $expected:expr) => {
        $crate::dynamic_softnpu::do_expect_frames(
            stringify!($phy),
            &$phy,
            $expected,
            None,
        )
    };
    ($phy:expr, $expected:expr, $dmac:expr) => {
        $crate::dynamic_softnpu::do_expect_frames(
            stringify!($phy),
            &$phy,
            $expected,
            Some($dmac),
        )
    };
}

const RING: usize = 1024;
const FBUF: usize = 4096;
const MTU: usize = 1500;
const RESUBMIT_STACK: u16 = 0x8000;
const MAX_RESUBMIT_HOPS: u8 = 8;
// User-level indicator a user program returns in egress.port. User programs
// never choose ports; switch.p4 resumes on the returned packet and routes it.
const USER_CONTINUE: u16 = 0;
const USER_DROP: u16 = 1;

pub fn v4_key(addr: Ipv4Addr) -> [u8; 4] {
    let k: u32 = addr.into();
    k.to_le_bytes()
}

pub fn v6_key(addr: Ipv6Addr) -> [u8; 16] {
    let k: u128 = addr.into();
    k.to_le_bytes()
}

pub fn ternary_ipv4_field(addr: Option<Ipv4Addr>) -> [u8; 5] {
    match addr {
        Some(a) => {
            let b = v4_key(a);
            [1, b[0], b[1], b[2], b[3]]
        }
        None => [0, 0, 0, 0, 0],
    }
}

pub fn ternary_ipv6_field(addr: Option<Ipv6Addr>) -> [u8; 17] {
    match addr {
        Some(a) => {
            let b = v6_key(a);
            [1, b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]
        }
        None => [0; 17],
    }
}

pub fn ternary_port_field(port: Option<u16>) -> [u8; 3] {
    match port {
        Some(p) => {
            let b = p.to_le_bytes();
            [1, b[0], b[1]]
        }
        None => [0, 0, 0],
    }
}

pub fn ternary_u8_field(v: Option<u8>) -> [u8; 2] {
    match v {
        Some(b) => [1, b],
        None => [0, 0],
    }
}

pub fn ternary_mac_field(mac: Option<[u8; 6]>) -> [u8; 7] {
    match mac {
        Some(m) => {
            // LE storage, like v4_key
            [1, m[5], m[4], m[3], m[2], m[1], m[0]]
        }
        None => [0, 0, 0, 0, 0, 0, 0]
    }
}

// Build a program_jump key; unspecified fields are wildcards.
#[derive(Default)]
pub struct JumpMatch {
    pub vlan_tci: Option<u16>,
    pub src_mac:  Option<[u8; 6]>,
    pub dst_mac:  Option<[u8; 6]>,
    pub src_ipv4: Option<Ipv4Addr>,
    pub dst_ipv4: Option<Ipv4Addr>,
    pub src_ipv6: Option<Ipv6Addr>,
    pub dst_ipv6: Option<Ipv6Addr>,
    pub udp_src:  Option<u16>,
    pub udp_dst:  Option<u16>,
    pub tcp_src:  Option<u16>,
    pub tcp_dst:  Option<u16>, 
}

pub fn build_jump_key(m: &JumpMatch) -> Vec<u8> {
    let mut key = Vec::with_capacity(73);
    key.extend_from_slice(&ternary_port_field(m.vlan_tci)); // VLAN_TCI
    key.extend_from_slice(&ternary_mac_field(m.src_mac));   // SRC_MAC
    key.extend_from_slice(&ternary_mac_field(m.dst_mac));   // DST_MAC
    key.extend_from_slice(&ternary_ipv4_field(m.src_ipv4)); // SRC_IPV4
    key.extend_from_slice(&ternary_ipv4_field(m.dst_ipv4)); // DST_IPV4
    key.extend_from_slice(&ternary_ipv6_field(m.src_ipv6)); // SRC_IPV6
    key.extend_from_slice(&ternary_ipv6_field(m.dst_ipv6)); // DST_IPV6
    key.extend_from_slice(&ternary_port_field(m.udp_src));  // UDP_SRC_PORT
    key.extend_from_slice(&ternary_port_field(m.udp_dst));  // UDP_DST_PORT
    key.extend_from_slice(&ternary_port_field(m.tcp_src));  // TCP_SRC_PORT
    key.extend_from_slice(&ternary_port_field(m.tcp_dst));  // TCP_DST_PORT
    key
}

pub struct SoftNpu<P: p4rs::Pipeline> {
    pub pipeline: Arc<Mutex<Option<P>>>,
    inner_phys: Option<Vec<InnerPhy<RING, FBUF, MTU>>>,
    outer_phys: Vec<Arc<OuterPhy<RING, FBUF, MTU>>>,
    _fb: Arc<FrameBuffer<FBUF, MTU>>,
    user_program: Arc<Mutex<HashMap<u16, Box<dyn p4rs::Pipeline>>>>,
}

impl<P: p4rs::Pipeline + 'static> SoftNpu<P> {
    /// Create a new SoftNpu ASIC emulator. The `radix` indicates the number of
    /// ports. The `pipeline` is the `x4c` compiled program that the ASIC will
    /// run. When `cpu_port` is set to true, sidecar data in `TxFrame` elements
    /// will be added to packets sent through port 0 (as a sidecar header) on
    /// the way to the ASIC.
    pub fn new(radix: usize, pipeline: P, cpu_port: bool) -> Self {
        let fb = Arc::new(FrameBuffer::<FBUF, MTU>::new());
        let mut inner_phys = Vec::new();
        let mut outer_phys = Vec::new();
        for i in 0..radix {
            let (rx_p, rx_c) = ring::<RING, FBUF, MTU>(fb.clone());
            let (tx_p, tx_c) = ring::<RING, FBUF, MTU>(fb.clone());
            let inner_phy = InnerPhy::new(i, rx_c, tx_p);
            let mut outer_phy = OuterPhy::new(i, rx_p, tx_c);
            inner_phys.push(inner_phy);
            if i == 0 && cpu_port {
                outer_phy.sidecar_encap = true;
            }
            outer_phys.push(Arc::new(outer_phy));
        }
        let inner_phys = Some(inner_phys);
        SoftNpu {
            inner_phys,
            outer_phys,
            _fb: fb,
            pipeline: Arc::new(Mutex::new(Some(pipeline))),
            user_program: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn load_user_program(
        &self,
        program_id: u16,
        pipeline: impl p4rs::Pipeline + 'static,
    ) {
        self.user_program
            .lock()
            .unwrap()
            .insert(program_id, Box::new(pipeline));
    }

    pub fn remove_user_program(
        &self, 
        program_id: u16
    ) {
        self.user_program
            .lock()
            .unwrap()
            .remove(&program_id);
    }

    pub fn run(&mut self) {
        let inner_phys = match self.inner_phys.take() {
            Some(phys) => phys,
            None => panic!("phys already in use"),
        };
        let pipe = self.pipeline.clone();
        let user_program = self.user_program.clone();
        spawn(move || {
            Self::do_run(inner_phys, pipe, user_program);
        });
    }

    fn do_run(
        inner_phys: Vec<InnerPhy<RING, FBUF, MTU>>, 
        pipeline: Arc<Mutex<Option<P>>>,
        user_program: Arc<Mutex<HashMap<u16, Box<dyn p4rs::Pipeline>>>>,
    ) {
        loop {
            // TODO: yes this is a highly suboptimal linear gather-scatter across
            // each ingress. Will update to something more concurrent eventually.
            for (i, ig) in inner_phys.iter().enumerate() {
                let mut egress_count = vec![0; inner_phys.len()];
                let mut frames_in = 0;

                for fp in ig.rx_c.consumable() {
                    frames_in += 1;
                    let content = ig.rx_c.read_mut(fp);

                    let mut pkt = packet_in::new(content);
                    
                    let port = i as u16;

                    // Flatten pipeline output into owned bytes so it can be re-fed to another pipeline.
                    let mut output: Vec<(Vec<u8>, u16)> = {
                        let mut guard = pipeline.lock().unwrap();
                        guard.as_mut().expect("pipeline not initialized")
                            .process_packet(port, &mut pkt)
                            .into_iter()
                            .map(|(o, p)| ([o.header_data.as_slice(), o.payload_data].concat(), p))
                            .collect()
                    };

                    let mut hops = 0u8;
                    while let Some(idx) = output.iter().position(|(_, p)| *p >= RESUBMIT_STACK) {
                        let (bytes, marker) = output.remove(idx);
                        let program_id = marker - RESUBMIT_STACK;
                        hops += 1;
                        if hops > MAX_RESUBMIT_HOPS {
                            softnpu_runtime_provider::resubmit_hops_exceeded!(|| program_id);
                            eprintln!("dropping packet: exceeded max resubmit hops (target {program_id})");
                            continue;
                        }

                        // switch -> user program. It may modify the packet and returns a drop
                        // indicator (USER_CONTINUE / USER_DROP), nothing else.
                        let returned: Vec<(Vec<u8>, u16)> = {
                            let mut guard = user_program.lock().unwrap();
                            let Some(up) = guard.get_mut(&program_id) else {
                                softnpu_runtime_provider::resubmit_no_program!(|| program_id);
                                eprintln!("dropping packet: no user program loaded for id {program_id}");
                                continue;
                            };
                            softnpu_runtime_provider::resubmit!(|| program_id);
                            let mut in_pkt = packet_in::new(&bytes[..]);
                            up.process_packet(port, &mut in_pkt)
                                .into_iter()
                                .map(|(o, p)| ([o.header_data.as_slice(), o.payload_data].concat(), p))
                                .collect()
                        };

                        // user program -> switch. Re-run the switch with RESUBMIT_STACK | indicator so
                        // switch.p4 drops or routes the (possibly modified) packet.
                        for (buf, indicator) in returned {
                            if indicator != USER_CONTINUE && indicator != USER_DROP {
                                eprintln!("dropping packet: program {program_id} returned invalid indicator {indicator:#x}");
                                continue;
                            }
                            let mut in_pkt = packet_in::new(&buf[..]);
                            let mut guard = pipeline.lock().unwrap();
                            for (o, p) in guard.as_mut().unwrap().process_packet(RESUBMIT_STACK | indicator, &mut in_pkt) {
                                output.push(([o.header_data.as_slice(), o.payload_data].concat(), p));
                            }
                        }
                    }
                    
                    for (bytes, out_port) in &output {
                        let out_port = *out_port as usize;
                        //
                        // get frame for packet
                        //
                        let phy = &inner_phys[out_port];
                        let eg = &phy.tx_p;
                        let mut fps = eg.reserve(1).unwrap();
                        let fp = fps.next().unwrap();

                        //
                        // emit headers + payload
                        //

                        eg.write_at(
                            fp,
                            bytes.as_slice(),
                            0,
                        );

                        egress_count[out_port] += 1;
                    }
                }
                ig.rx_c.consume(frames_in).unwrap();
                ig.rx_counter.fetch_add(frames_in, Ordering::Relaxed);

                for (j, n) in egress_count.iter().enumerate() {
                    if *n == 0 {
                        continue;
                    }
                    let phy = &inner_phys[j];
                    phy.tx_p.produce(*n).unwrap();
                    phy.tx_counter.fetch_add(*n, Ordering::Relaxed);
                }
            }
        }
    }

    pub fn phy(&self, i: usize) -> Arc<OuterPhy<RING, FBUF, MTU>> {
        self.outer_phys[i].clone()
    }

    pub fn add_table_entry(
        &self,
        table: &str,
        action: &str,
        keyset_data: &[u8],
        parameter_data: &[u8],
    ) {
        let mut guard = self.pipeline.lock().unwrap();
        if let Some(p) = guard.as_mut() {
            p.add_table_entry(table, action, keyset_data, parameter_data, 0);
        }
    }

    pub fn remove_table_entry(&self, table: &str, keyset_data: &[u8]) {
        let mut guard = self.pipeline.lock().unwrap();
        if let Some(p) = guard.as_mut() {
            p.remove_table_entry(table, keyset_data);
        }
    }

    pub fn add_user_program_table_entry(
        &self,
        program_id: u16,
        table: &str,
        action: &str,
        keyset_data: &[u8],
        parameter_data: &[u8],
    ) {
        let mut up = self.user_program.lock().unwrap();
        if let Some(p) = up.get_mut(&program_id) {
            p.add_table_entry(table, action, keyset_data, parameter_data, 0);
        }
    }

    pub fn remove_user_program_table_entry(
        &self,
        program_id: u16,
        table: &str,
        keyset_data: &[u8],
    ) {
        let mut up = self.user_program.lock().unwrap();
        if let Some(p) = up.get_mut(&program_id) {
            p.remove_table_entry(table, keyset_data);
        }
    }
}

pub struct InnerPhy<const R: usize, const N: usize, const F: usize> {
    pub index: usize,
    rx_c: RingConsumer<R, N, F>,
    tx_p: RingProducer<R, N, F>,
    tx_counter: AtomicUsize,
    rx_counter: AtomicUsize,
}

pub struct OuterPhy<const R: usize, const N: usize, const F: usize> {
    pub index: usize,
    pub mac: [u8; 6],
    rx_p: RingProducer<R, N, F>,
    tx_c: RingConsumer<R, N, F>,
    tx_counter: AtomicUsize,
    rx_counter: AtomicUsize,
    sidecar_encap: bool,
}

unsafe impl<const R: usize, const N: usize, const F: usize> Send
    for OuterPhy<R, N, F>
{
}

unsafe impl<const R: usize, const N: usize, const F: usize> Sync
    for OuterPhy<R, N, F>
{
}

pub struct Interface6<const R: usize, const N: usize, const F: usize> {
    pub phy: Arc<OuterPhy<R, N, F>>,
    pub addr: Ipv6Addr,
    pub sc_egress: u16,
}

impl<const R: usize, const N: usize, const F: usize> Interface6<R, N, F> {
    pub fn new(phy: Arc<OuterPhy<R, N, F>>, addr: Ipv6Addr) -> Self {
        Self {
            phy,
            addr,
            sc_egress: 0,
        }
    }

    pub fn send(
        &self,
        mac: [u8; 6],
        ip: Ipv6Addr,
        payload: &[u8],
    ) -> Result<(), anyhow::Error> {
        let n = 40 + payload.len();
        let mut buf = [0u8; F];
        packet::v6(self.addr, ip, payload, &mut buf);
        let mut txf = TxFrame::new(mac, 0x86dd, &buf[..n]);
        txf.sc_egress = self.sc_egress;
        self.phy.send(&[txf])?;
        Ok(())
    }
}

pub struct Interface4<const R: usize, const N: usize, const F: usize> {
    pub phy: Arc<OuterPhy<R, N, F>>,
    pub addr: Ipv4Addr,
    pub sc_egress: u16,
}

impl<const R: usize, const N: usize, const F: usize> Interface4<R, N, F> {
    pub fn new(phy: Arc<OuterPhy<R, N, F>>, addr: Ipv4Addr) -> Self {
        Self { 
            phy, 
            addr, 
            sc_egress: 0,
        }
    }

    pub fn send_ipv4(
        &self,
        mac: [u8; 6],
        ip: Ipv4Addr,
        payload: &[u8],
    ) -> Result<Vec<u8>, anyhow::Error> {
        let n = 20 + payload.len();
        let mut buf = [0u8; F];
        packet::v4(self.addr, ip, IpNextHeaderProtocols::Test1, payload, &mut buf);
        let out = buf[..n].to_vec();
        let mut txf = TxFrame::new(mac, 0x0800, &out);
        txf.sc_egress = self.sc_egress;
        self.phy.send(&[txf])?;
        Ok(out)
    }

    pub fn send_udp(
        &self,
        mac: [u8; 6],
        ip: Ipv4Addr,
        src_port: u16,
        dst_port: u16,
        payload: &[u8],
    ) -> Result<Vec<u8>, anyhow::Error> {
        let buf = packet::v4_udp(self.addr, ip, src_port, dst_port, payload);
        let mut txf = TxFrame::new(mac, 0x0800, &buf);
        txf.sc_egress = self.sc_egress;
        self.phy.send(&[txf])?;
        Ok(buf)
    }
}

pub struct TxFrame<'a> {
    pub dst: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
    pub sc_egress: u16,
    pub vid: Option<u16>,
}

pub struct RxFrame<'a> {
    pub src: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
    pub vid: Option<u16>,
}

impl<'a> RxFrame<'a> {
    pub fn new(src: [u8; 6], ethertype: u16, payload: &'a [u8]) -> Self {
        Self { src, ethertype, payload, vid: None }
    }
    pub fn newv(src: [u8; 6], ethertype: u16, payload: &'a [u8], vid: u16) -> Self {
        Self { src, ethertype, payload, vid: Some(vid) }
    }
}

impl<'a> TxFrame<'a> {
    pub fn new(dst: [u8; 6], ethertype: u16, payload: &'a [u8]) -> Self {
        Self { dst, ethertype, payload, sc_egress: 0, vid: None }
    }
    pub fn newv(dst: [u8; 6], ethertype: u16, payload: &'a [u8], vid: u16) -> Self {
        Self { dst, ethertype, payload, sc_egress: 0, vid: Some(vid) }
    }
}

#[derive(Clone)]
pub struct OwnedFrame {
    pub dst: [u8; 6],
    pub src: [u8; 6],
    pub vid: Option<u16>,
    pub ethertype: u16,
    pub payload: Vec<u8>,
}

impl OwnedFrame {
    pub fn new(
        dst: [u8; 6],
        src: [u8; 6],
        ethertype: u16,
        vid: Option<u16>,
        payload: Vec<u8>,
    ) -> Self {
        Self {
            dst,
            src,
            vid,
            ethertype,
            payload,
        }
    }
}

impl<const R: usize, const N: usize, const F: usize> InnerPhy<R, N, F> {
    pub fn new(
        index: usize,
        rx_c: RingConsumer<R, N, F>,
        tx_p: RingProducer<R, N, F>,
    ) -> Self {
        Self {
            index,
            rx_c,
            tx_p,
            tx_counter: AtomicUsize::new(0),
            rx_counter: AtomicUsize::new(0),
        }
    }
}

impl<const R: usize, const N: usize, const F: usize> OuterPhy<R, N, F> {
    pub fn new(
        index: usize,
        rx_p: RingProducer<R, N, F>,
        tx_c: RingConsumer<R, N, F>,
    ) -> Self {
        let mut rng = rand::rng();
        let m = rng.random_range::<u32, _>(0xf00000..0xffffff).to_le_bytes();
        let mac = [0xa8, 0x40, 0x25, m[0], m[1], m[2]];

        Self {
            index,
            rx_p,
            tx_c,
            mac,
            tx_counter: AtomicUsize::new(0),
            rx_counter: AtomicUsize::new(0),
            sidecar_encap: false,
        }
    }

    pub fn send(&self, frames: &[TxFrame<'_>]) -> Result<(), xfr::Error> {
        let n = frames.len();
        let fps = self.rx_p.reserve(n)?;
        for (i, fp) in fps.enumerate() {
            let f = &frames[i];
            self.rx_p.write_at(fp, f.dst.as_slice(), 0);
            self.rx_p.write_at(fp, &self.mac, 6);
            let mut off = 12;
            if self.sidecar_encap {
                self.rx_p
                    .write_at(fp, 0x0901u16.to_be_bytes().as_slice(), off);
                off += 2;
                // sc_code = SC_FWD_FROM_USERSPACE
                self.rx_p.write_at(fp, &[0u8], off);
                off += 1;
                // sc_ingress
                let ingress = f.sc_egress;
                self.rx_p
                    .write_at(fp, ingress.to_be_bytes().as_slice(), off);
                off += 2;
                // sc_egress
                let egress = f.sc_egress;
                self.rx_p.write_at(fp, egress.to_be_bytes().as_slice(), off);
                off += 2;
                // sc_ether_type
                self.rx_p.write_at(
                    fp,
                    f.ethertype.to_be_bytes().as_slice(),
                    off,
                );
                off += 2;
                // sc_payload
                self.rx_p.write_at(fp, [0u8; 16].as_slice(), off);
                off += 16;
            } else if let Some(vid) = f.vid {
                self.rx_p
                    .write_at(fp, 0x8100u16.to_be_bytes().as_slice(), off);
                off += 2;
                self.rx_p.write_at(fp, vid.to_be_bytes().as_slice(), off);
                off += 2;
                self.rx_p.write_at(
                    fp,
                    f.ethertype.to_be_bytes().as_slice(),
                    off,
                );
                off += 2;
            } else {
                self.rx_p.write_at(
                    fp,
                    f.ethertype.to_be_bytes().as_slice(),
                    off,
                );
                off += 2;
            }

            self.rx_p.write_at(fp, f.payload, off);
        }
        self.rx_p.produce(n)?;
        self.tx_counter.fetch_add(n, Ordering::Relaxed);
        Ok(())
    }

    pub fn recv(&self) -> Vec<OwnedFrame> {
        let mut buf = Vec::new();
        loop {
            for fp in self.tx_c.consumable() {
                let b = self.tx_c.read(fp);
                let mut et = u16::from_be_bytes([b[12], b[13]]);
                let mut vid: Option<u16> = None;
                let payload = if et == 0x8100 {
                    let v = u16::from_be_bytes([b[14], b[15]]);
                    et = u16::from_be_bytes([b[16], b[17]]);
                    vid = Some(v);
                    b[18..].to_vec()
                } else {
                    b[14..].to_vec()
                };
                let frame = OwnedFrame::new(
                    b[0..6].try_into().unwrap(),
                    b[6..12].try_into().unwrap(),
                    et,
                    vid,
                    payload,
                );
                buf.push(frame);
            }
            if !buf.is_empty() {
                break;
            }
        }
        self.tx_c.consume(buf.len()).unwrap();
        self.rx_counter.fetch_add(buf.len(), Ordering::Relaxed);

        buf
    }

    pub fn recv_buffer_len(&self) -> usize {
        self.tx_c.consumable().count()
    }

    pub fn tx_count(&self) -> usize {
        self.tx_counter.load(Ordering::Relaxed)
    }

    pub fn rx_count(&self) -> usize {
        self.rx_counter.load(Ordering::Relaxed)
    }
}