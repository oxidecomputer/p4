use crate::dynamic_softnpu::{
    build_jump_key, ternary_ipv4_field, ternary_mac_field, ternary_port_field, 
    ternary_u8_field, v4_key, Interface4, JumpMatch, RxFrame, SoftNpu
};
use crate::{dynamic_expect_frames as expect_frames, muffin_man};
use std::net::Ipv4Addr;

mod user_program_60 {
    p4_macro::use_p4!(p4 = "test/src/p4/user_program_60.p4", pipeline_name = "user_program_60");
}

const ET: u16 = 0x0800;
const UDP: u8 = 17;
const MODIFY_MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x60];

// Key for user_program_60's 'tbl'; unspecified fields are wildcards.
// Field order must match the table key in user_program_60.p4.
#[derive(Default)]
struct RuleMatch {
    src_mac:  Option<[u8; 6]>,
    dst_mac:  Option<[u8; 6]>,
    src_ipv4: Option<Ipv4Addr>,
    dst_ipv4: Option<Ipv4Addr>,
    protocol: Option<u8>,
    udp_src:  Option<u16>,
    udp_dst:  Option<u16>,
}

fn build_rule_key(m: &RuleMatch) -> Vec<u8> {
    let mut key = Vec::with_capacity(32);
    key.extend_from_slice(&ternary_mac_field(m.src_mac));   // SRC_MAC
    key.extend_from_slice(&ternary_mac_field(m.dst_mac));   // DST_MAC
    key.extend_from_slice(&ternary_ipv4_field(m.src_ipv4)); // SRC_IPV4
    key.extend_from_slice(&ternary_ipv4_field(m.dst_ipv4)); // DST_IPV4
    key.extend_from_slice(&ternary_u8_field(m.protocol));   // PROTOCOL
    key.extend_from_slice(&ternary_port_field(m.udp_src));  // UDP_SRC_PORT
    key.extend_from_slice(&ternary_port_field(m.udp_dst));  // UDP_DST_PORT
    key
}

///
///   Part 1, program_jump matching: every way traffic can be sent to a user program.
///   Diverted traffic goes switch -> program 60 -> switch -> route_ipv4 (10.0.60.0/24) -> phy60.
///   Program 60 has no rules for these flows, so they return unchanged (re-parsed by the switch).
///
///   IP + port   src or dst 10.0.60.1  AND  src or dst port 6001   (was 20, 30, 60)
///   IP only     src 10.0.60.3, or dst 10.0.60.2, any/no ports     (was 40)
///   port only   src or dst port 6002, any IPs                     (was 50)
///   partial     IP matches but not port, or port but not IP       -> no jump, 0 <-> 1 swap
///
///   Part 2, program 60 rules (keys on eth/ipv4/udp fields):
///
///   dst .20 + protocol UDP          -> drop          -> switch drops it (no re-parse)
///   dst .20, not UDP                -> no rule       -> phy60, unchanged
///                                      (program_jump has no protocol field, so it can't skip this jump)
///   dst .21 + udp dst 6021          -> set_src_mac   -> phy60 with MODIFY_MAC
///   dst .21, other port             -> no rule       -> phy60, unchanged
///   src/dst MAC + dst .22           -> set_dst_ip    -> 10.0.1.5 has no route -> switch drops it
///
///                    *~~~~~~~~~~~~~~~*   jump (program_jump)   *~~~~~~~~~~~~~~~~~~~~~*
///                    ~               ~ ----------------------> ~                     ~
///                    ~   switch.p4   ~                         ~  user_program_60.p4 ~
///                    ~   (system)    ~ <---------------------- ~     (program 60)    ~
///                    ~               ~ return + drop indicator ~                     ~
///                    *~~~~~~~~~~~~~~~*                         *~~~~~~~~~~~~~~~~~~~~~*
///                     |       |     |
///             rx | tx |       |     +-------------------------------+
///                v    |       |   tx | rx                           | tx (routed)
///  *=======*          |       |      v      *=======*           *========*
///  |       | ---------+       +-----------  |       |           |        |
///  | phy 0 |                                | phy 1 |           | phy 60 |
///  |       | <--------+       +-----------> |       |           |        |
///  *=======*                                *=======*           *========*
///

#[test]
fn user_prog_60() -> Result<(), anyhow::Error> {
    let mut npu = SoftNpu::new(61, crate::switch_program::main_pipeline::new(61), false);
    npu.load_user_program(60, user_program_60::main_pipeline::new(61));

    let phy0 = npu.phy(0);
    let phy1 = npu.phy(1);
    let phy60 = npu.phy(60); // egress port for user_program_60

    npu.run();

    let target_ip   = Ipv4Addr::new(10, 0, 60, 1);  // IP + port
    let dst_only_ip = Ipv4Addr::new(10, 0, 60, 2);  // IP only (dst)
    let src_only_ip = Ipv4Addr::new(10, 0, 60, 3);  // IP only (src)
    let other_ip    = Ipv4Addr::new(10, 0, 60, 50); // matches nothing on its own
    let target_port: u16    = 6001;                 // IP + port
    let port_only_port: u16 = 6002;                 // port only
    let other_port: u16     = 6050;                 // matches nothing

    let drop_ip     = Ipv4Addr::new(10, 0, 60, 20); // rule: drop UDP
    let modify_ip   = Ipv4Addr::new(10, 0, 60, 21); // rule: set_src_mac on port 6021
    let strand_ip   = Ipv4Addr::new(10, 0, 60, 22); // rule: set_dst_ip to an unrouted address
    let modify_port: u16 = 6021;
    let unrouted_ip = Ipv4Addr::new(10, 0, 1, 5);   // switch has no route_ipv4 entry for this

    // ---- switch: program_jump ----

    let mut jumps = Vec::new();

    // IP + port: src or dst IP, combined with src or dst port (4 entries)
    for (src_ipv4, dst_ipv4) in [(Some(target_ip), None), (None, Some(target_ip))] {
        for (udp_src, udp_dst) in [(Some(target_port), None), (None, Some(target_port))] {
            jumps.push(JumpMatch { src_ipv4, dst_ipv4, udp_src, udp_dst, ..Default::default() });
        }
    }
    
    // IP only: ports wildcarded, so non-UDP traffic matches too
    jumps.push(JumpMatch { src_ipv4: Some(src_only_ip), ..Default::default() });
    jumps.push(JumpMatch { dst_ipv4: Some(dst_only_ip), ..Default::default() });

    // Port only: IPs wildcarded
    jumps.push(JumpMatch { udp_src: Some(port_only_port), ..Default::default() });
    jumps.push(JumpMatch { udp_dst: Some(port_only_port), ..Default::default() });

    // Rule targets: send everything for .20/.21/.22 to program 60
    for addr in [drop_ip, modify_ip, strand_ip] {
        jumps.push(JumpMatch {dst_ipv4: Some(addr), ..Default::default() });
    }

    for m in &jumps {
        npu.add_table_entry(
            "ingress.configure_programs.program_jump",
            "set_user_program_id",
            &build_jump_key(m),
            &60u16.to_le_bytes(),
        );
    }

    // switch: route packets returned from program 60 to phy60
    npu.add_table_entry(
        "ingress.post_user_program.route_ipv4",
        "forward",
        &[10, 0, 60, 0, 24],
        &60u16.to_le_bytes(),
    );

    // ---- program 60 rules ----
    // Packets matching no rule continue unchanged (default NoAction).

    // drop: UDP to .20 only (protocol key); other protocols to .20 continue
    npu.add_user_program_table_entry(
        60,
        "ingress.tbl",
        "drop",
        &build_rule_key(&RuleMatch {
            dst_ipv4: Some(drop_ip),
            protocol: Some(UDP),
            ..Default::default()
        }),
        &[],
    );

    // modify: .21 on udp dst 6021 only (port key); rule supplies the new MAC
    let mut mac = MODIFY_MAC;
    mac.reverse(); // params are stored LE
    npu.add_user_program_table_entry(
        60,
        "ingress.tbl",
        "set_src_mac",
        &build_rule_key(&RuleMatch {
            dst_ipv4: Some(modify_ip),
            udp_dst: Some(modify_port),
            ..Default::default()
        }),
        &mac,
    );

    // modify into an effective drop: rewrite dst to an address the switch
    // can't route (MAC keys)
    npu.add_user_program_table_entry(
        60,
        "ingress.tbl",
        "set_dst_ip",
        &build_rule_key(&RuleMatch {
            src_mac: Some(phy1.mac),
            dst_mac: Some(phy0.mac),
            dst_ipv4: Some(strand_ip),
            ..Default::default()
        }),
        &v4_key(unrouted_ip),
    );

    let msg        = muffin_man!();
    let pkt0       = Interface4::new(phy0.clone(), Ipv4Addr::new(10, 0, 0, 5));
    let pkt1       = Interface4::new(phy1.clone(), Ipv4Addr::new(10, 0, 1, 5));
    let target_src = Interface4::new(phy1.clone(), target_ip);
    let src_only   = Interface4::new(phy1.clone(), src_only_ip);
    let other_src  = Interface4::new(phy1.clone(), other_ip);

    // ---- Part 1: jump matching ----

    // No jump: plain 0 <-> 1 swap (same as hub-style)
    let sent0 = pkt0.send_ipv4(phy1.mac, Ipv4Addr::new(10, 0, 1, 5), msg.0)?;
    expect_frames!(phy1, &[RxFrame::new(phy0.mac, ET, &sent0[20..])]);

    let sent1 = pkt1.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 0, 5), msg.1)?;
    expect_frames!(phy0, &[RxFrame::new(phy1.mac, ET, &sent1[20..])]);


    // IP + port
    let sent2 = target_src.send_udp(phy0.mac, other_ip, target_port, other_port, msg.2)?;
    let sent3 = target_src.send_udp(phy0.mac, other_ip, other_port, target_port, msg.3)?;
    let sent4 = other_src.send_udp(phy0.mac, target_ip, target_port, other_port, msg.4)?;
    let sent5 = other_src.send_udp(phy0.mac, target_ip, other_port, target_port, msg.5)?;

    
    // IP only (non-UDP)
    let sent6 = src_only.send_ipv4(phy0.mac, other_ip, msg.6)?;     // src IP only
    let sent7 = other_src.send_ipv4(phy0.mac, dst_only_ip, msg.7)?; // dst IP only


    // Port only
    let sent8 = pkt1.send_udp(phy0.mac, other_ip, port_only_port, other_port, msg.8)?;
    let sent9 = pkt1.send_udp(phy0.mac, other_ip, other_port, port_only_port, msg.9)?;

    expect_frames!(
        phy60,
        &[
            RxFrame::new(phy1.mac, ET, &sent2[28..]),
            RxFrame::new(phy1.mac, ET, &sent3[28..]),
            RxFrame::new(phy1.mac, ET, &sent4[28..]),
            RxFrame::new(phy1.mac, ET, &sent5[28..]),
            RxFrame::new(phy1.mac, ET, &sent6[20..]),
            RxFrame::new(phy1.mac, ET, &sent7[20..]),
            RxFrame::new(phy1.mac, ET, &sent8[28..]),
            RxFrame::new(phy1.mac, ET, &sent9[28..]),
        ]
    );


    // Partial matches: no jump, normal 0 <-> 1 swap
    let sent10 = target_src.send_udp(phy0.mac, other_ip, other_port, other_port, msg.10)?;
    let sent11 = other_src.send_udp(phy0.mac, other_ip, target_port, other_port, msg.11)?;
    let sent12 = other_src.send_ipv4(phy0.mac, other_ip, msg.12)?;

    expect_frames!(
        phy0,
        &[
            RxFrame::new(phy1.mac, ET, &sent10[28..]),
            RxFrame::new(phy1.mac, ET, &sent11[28..]),
            RxFrame::new(phy1.mac, ET, &sent12[20..]),
        ]
    );


    // ---- Part 2: program 60 rules ----
    // Dropped packets are sent before the canaries: if one leaked,
    // it would reach phy60 first and fail the payload check.

    let _dropped  = other_src.send_udp(phy0.mac, drop_ip, other_port, other_port, msg.13)?;
    let sent13    = other_src.send_ipv4(phy0.mac, drop_ip, msg.14)?;
    let _stranded = other_src.send_udp(phy0.mac, strand_ip, other_port, other_port, msg.15)?;
    let sent14    = other_src.send_udp(phy0.mac, modify_ip, other_port, other_port, msg.16)?;
    let sent15    = other_src.send_udp(phy0.mac, modify_ip, other_port, modify_port, msg.17)?;

    expect_frames!(
        phy60,
        &[
            RxFrame::new(phy1.mac, ET, &sent13[20..]),
            RxFrame::new(phy1.mac, ET, &sent14[28..]),
            RxFrame::new(MODIFY_MAC, ET, &sent15[28..]),
        ]
    );

    // Traffic counts
    assert_eq!(phy0.tx_count(), 1usize); // sent0
    assert_eq!(phy0.rx_count(), 4usize); // sent1, sent10, sent11, sent12

    assert_eq!(phy1.tx_count(), 17usize); // sent1 .. sent12, _dropped, sent13, _stranded, sent14, sent15
    assert_eq!(phy1.rx_count(), 1usize); // sent0

    assert_eq!(phy60.tx_count(), 0usize);
    assert_eq!(phy60.rx_count(), 11usize); // sent2 .. sent9, sent13, sent14, sent15 (_dropped, _stranded never arrive)

    Ok(())
}
