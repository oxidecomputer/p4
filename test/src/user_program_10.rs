use crate::dynamic_softnpu::{build_jump_key, Interface4, JumpMatch, RxFrame, SoftNpu};
use crate::{dynamic_expect_frames as expect_frames, muffin_man};
use std::net::Ipv4Addr;

mod user_program_10 {
    p4_macro::use_p4!(p4 = "test/src/p4/user_program_10.p4", pipeline_name = "user_program_10");
}

const ET: u16 = 0x0800;

/// Source MAC that program 10's `set_src_mac` rule writes for 10.0.10.7.
const MODIFY_MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x10];

///
///   Only flows with a user rule jump to program 10. Everything else stays in switch.p4.
///
///   src 10.0.10.5  -> no jump (no rule for it) -> switch 0 <-> 1 swap -> phy0, unchanged
///   src 10.0.10.6  -> jump -> `drop` rule        -> switch drops it
///   src 10.0.10.7  -> jump -> `set_src_mac` rule -> switch routes it -> phy10 with MODIFY_MAC
///
///                    *~~~~~~~~~~~~~~~*   jump (.6, .7 only)    *~~~~~~~~~~~~~~~~~~~~~*
///                    ~               ~ ----------------------> ~                     ~
///                    ~   switch.p4   ~                         ~  user_program_10.p4 ~
///                    ~   (system)    ~ <---------------------- ~     (program 10)    ~
///                    ~               ~ return + drop indicator ~                     ~
///                    *~~~~~~~~~~~~~~~*                         *~~~~~~~~~~~~~~~~~~~~~*
///                     |       |     |
///             rx | tx |       |     +-------------------------------+
///                v    |       |  tx | rx                            | tx (routed)
///  *=======*          |       |     v       *=======*           *========*
///  |       | ---------+       +-----------  |       |           |        |
///  | phy 0 |                                | phy 1 |           | phy 10 |
///  |       | <--------+       +-----------> |       |           |        |
///  *=======*   (no jump: .5, plain swap)    *=======*           *========*
///

#[test]
fn user_prog_10() -> Result<(), anyhow::Error> {
    let mut npu = SoftNpu::new(11, crate::switch_program::main_pipeline::new(11), false);
    npu.load_user_program(10, user_program_10::main_pipeline::new(11));

    let phy0 = npu.phy(0);
    let phy1 = npu.phy(1);
    let phy10 = npu.phy(10); // egress port for traffic returned from user_program_10

    npu.run();

    let no_rule_ip = Ipv4Addr::new(10, 0, 10, 5); // no user rule, so no jump entry
    let drop_ip    = Ipv4Addr::new(10, 0, 10, 6);
    let modify_ip  = Ipv4Addr::new(10, 0, 10, 7);

    // switch: only flows that have a user rule jump to program 10
    for addr in [drop_ip, modify_ip] {        
        npu.add_table_entry(
            "ingress.configure_programs.program_jump",
            "set_user_program_id",
            &build_jump_key(&JumpMatch { src_ipv4: Some(addr), ..Default::default() }),
            &10u16.to_le_bytes(),
        );
    }

    // user program 10 rules (LPM key: address + prefix length)
    npu.add_user_program_table_entry(
        10,
        "ingress.tbl",
        "drop",
        &[10, 0, 10, 6, 32],
        &[],
    );

    let mut mac = MODIFY_MAC;
    mac.reverse(); // params are stored LE

    npu.add_user_program_table_entry(
        10,
        "ingress.tbl",
        "set_src_mac",
        &[10, 0, 10, 7, 32],
        &mac,
    );

    //switch: route packets returned from program 10 to phy10
    npu.add_table_entry(
        "ingress.post_user_program.route_ipv4",
        "forward",
        &[10, 0, 0, 0, 8],
        &10u16.to_le_bytes(),
    );

    let msg          = muffin_man!();
    let pkt0         = Interface4::new(phy0.clone(), Ipv4Addr::new(10, 0, 0, 5));
    let pkt1         = Interface4::new(phy1.clone(), Ipv4Addr::new(10, 0, 1, 5));
    let no_rule      = Interface4::new(phy1.clone(), no_rule_ip);
    let drop_pkt     = Interface4::new(phy1.clone(), drop_ip);
    let modify_pkt   = Interface4::new(phy1.clone(), modify_ip);
    let dst          = Ipv4Addr::new(10, 0, 0, 5);

    // Plain 0 <-> 1 swap
    let sent0 = pkt0.send_ipv4(phy1.mac, Ipv4Addr::new(10, 0, 1, 5), msg.0)?;
    expect_frames!(phy1, &[RxFrame::new(phy0.mac, ET, &sent0[20..])]);

    let sent1 = pkt1.send_ipv4(phy0.mac, dst, msg.1)?;
    expect_frames!(phy0, &[RxFrame::new(phy1.mac, ET, &sent1[20..])]);

    // Not hitting the user program: .5 has no jump entry, switch swaps it to phy0 unchanged
    let sent2 = no_rule.send_ipv4(phy0.mac, dst, msg.2)?;
    expect_frames!(phy0, &[RxFrame::new(phy1.mac, ET, &sent2[20..])]);

    // Hitting the user program, drop: if msg.3 leaked it would reach
    // phy10 before sent4 and fail the MAC/payload check
    let _dropped = drop_pkt.send_ipv4(phy0.mac, dst, msg.3)?;
    let sent4 = modify_pkt.send_ipv4(phy0.mac, dst, msg.4)?;
    expect_frames!(phy10, &[RxFrame::new(MODIFY_MAC, ET, &sent4[20..])]); 

    // Mixed: each packet takes its own path through the switch
    let sent5 = modify_pkt.send_ipv4(phy0.mac, dst, msg.5)?; // jump    -> modify -> phy10
    expect_frames!(phy10, &[RxFrame::new(MODIFY_MAC, ET, &sent5[20..])]);
    let sent6 = no_rule.send_ipv4(phy0.mac, dst, msg.6)?;    // no jump -> phy0
    expect_frames!(phy0,  &[RxFrame::new(phy1.mac,   ET, &sent6[20..])]);
    let sent7 = modify_pkt.send_ipv4(phy0.mac, dst, msg.7)?; // jump    -> modify -> phy10
    expect_frames!(phy10, &[RxFrame::new(MODIFY_MAC, ET, &sent7[20..])]);
    let sent8 = no_rule.send_ipv4(phy0.mac, dst, msg.8)?;    // no jump -> phy0
    expect_frames!(phy0,  &[RxFrame::new(phy1.mac,   ET, &sent8[20..])]);

    // Traffic counts
    assert_eq!(phy0.tx_count(), 1usize); // sent0
    assert_eq!(phy0.rx_count(), 4usize); // sent1, sent2, sent6, sent8 (no jump)

    assert_eq!(phy1.tx_count(), 8usize); // sent1, sent2, msg.3, sent4, sent5, sent6, sent7, sent8
    assert_eq!(phy1.rx_count(), 1usize); // sent0

    assert_eq!(phy10.tx_count(), 0usize);
    assert_eq!(phy10.rx_count(), 3usize); // sent4, sent5, sent7 (msg.3 dropped) via switch -> user_program_10 -> switch

    Ok(())
}
