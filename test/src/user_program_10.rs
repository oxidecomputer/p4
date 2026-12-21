use crate::dynamic_softnpu::{Interface4, RxFrame, SoftNpu, ternary_ip_field, ternary_port_field};
use crate::{dynamic_expect_frames as expect_frames, muffin_man};
use std::net::Ipv4Addr;

mod user_program_10 {
    p4_macro::use_p4!(p4 = "test/src/p4/user_program_10.p4", pipeline_name = "user_program_10");
}

const ET: u16 = 0x0800;

/// Source MAC written only by user_program_10's `modify` action.
const MODIFY_MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x10];


///
///   switch.p4 -> user_program_10.p4 -> switch.p4 -> port chosen by program 10
///
///   src 10.0.10.5  -> `forward(10)`          -> back to switch -> phy10, unchanged
///   src 10.0.10.6  -> no entry, `drop`       -> nothing returned
///   src 10.0.10.7  -> `modify(10)`           -> back to switch -> phy10, src MAC rewritten
///   anything else  -> no program_jump match  -> 0 <-> 1 swap
///
///                    *~~~~~~~~~~~~~~~*   jump (program_jump)   *~~~~~~~~~~~~~~~~~~~~~*
///                    ~               ~ ----------------------> ~                     ~
///                    ~   switch.p4   ~                         ~  user_program_10.p4 ~
///                    ~   (system)    ~ <---------------------- ~     (program 10)    ~
///                    ~               ~  return + chosen port   ~                     ~
///                    *~~~~~~~~~~~~~~~*                         *~~~~~~~~~~~~~~~~~~~~~*
///                     |       |     |
///             rx | tx |       |     +-------------------------------+
///                v    |       |   tx | rx                           | tx (returned)
///  *=======*          |       |      v      *=======*           *========*
///  |       | ---------+       +-----------  |       |           |        |
///  | phy 0 |                                | phy 1 |           | phy 10 |
///  |       | <--------+       +-----------> |       |           |        |
///  *=======*                                *=======*           *========*
///                                                                        *========*


#[test]
fn user_prog_10() -> Result<(), anyhow::Error> {
    let mut npu = SoftNpu::new(11, crate::switch_program::main_pipeline::new(11), false);
    npu.load_user_program(10, user_program_10::main_pipeline::new(11));

    let phy0 = npu.phy(0);
    let phy1 = npu.phy(1);
    let phy10 = npu.phy(10); // egress port for user_program_10

    npu.run();

    let fwd_ip    = Ipv4Addr::new(10, 0, 10, 5);
    let drop_ip   = Ipv4Addr::new(10, 0, 10, 6);
    let modify_ip = Ipv4Addr::new(10, 0, 10, 7);

    // All three sources jump to program 10
    for addr in [fwd_ip, drop_ip, modify_ip] {
        let mut jump_key = Vec::with_capacity(16);
        jump_key.extend_from_slice(&ternary_ip_field(Some(addr))); // SRC_IP
        jump_key.extend_from_slice(&ternary_ip_field(None));       // DST_IP
        jump_key.extend_from_slice(&ternary_port_field(None));     // SRC_PORT
        jump_key.extend_from_slice(&ternary_port_field(None));     // DST_PORT

        npu.add_table_entry(
            "ingress.configure_programs.program_jump",
            "set_user_program_id",
            &jump_key,
            &10u16.to_le_bytes(),
        );

        // Program 10 decides the outcome. drop_ip deliberately has no entry -> default drop.
        npu.add_user_program_table_entry(
            10,
            "ingress.tbl",
            "forward",
            &[10, 0, 10, 5, 32],
            &10u16.to_le_bytes(),
        );

        npu.add_user_program_table_entry(
            10,
            "ingress.tbl",
            "modify",
            &[10, 0, 10, 7, 32],
            &10u16.to_le_bytes(),
        );
    }

    let msg          = muffin_man!();
    let pkt0         = Interface4::new(phy0.clone(), Ipv4Addr::new(10, 0, 0, 5));
    let pkt1         = Interface4::new(phy1.clone(), Ipv4Addr::new(10, 0, 1, 5));
    let fwd_pkt      = Interface4::new(phy1.clone(), fwd_ip);
    let drop_pkt     = Interface4::new(phy1.clone(), drop_ip);
    let modify_pkt   = Interface4::new(phy1.clone(), modify_ip);

    // No jump: plain 0 <-> 1 swap
    let sent0 = pkt0.send_ipv4(phy1.mac, Ipv4Addr::new(10, 0, 1, 5), msg.0)?;
    expect_frames!(phy1, &[RxFrame::new(phy0.mac, ET, &sent0[20..])]);

    let sent1 = pkt1.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 0, 5), msg.1)?;
    expect_frames!(phy0, &[RxFrame::new(phy1.mac, ET, &sent1[20..])]);

    // Forwarded: switch -> program 10 -> switch -> phy10, unchanged
    let sent2 = fwd_pkt.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 0, 5), msg.2)?;
    expect_frames!(phy10, &[RxFrame::new(phy1.mac, ET, &sent2[20..])]);

    // Dropped: if msg.3 leaked it would arrive on phy10 before sent4 and fail the payload check
    let _dropped = drop_pkt.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 0, 5), msg.3)?;
    let sent4 = fwd_pkt.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 0, 5), msg.4)?;
    expect_frames!(phy10, &[RxFrame::new(phy1.mac, ET, &sent4[20..])]); 

    // Modified: only program 10 writes MODIFY_MAC, and only the switch sends it to phy10
    let sent5 = modify_pkt.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 0, 5), msg.5)?;
    expect_frames!(phy10, &[RxFrame::new(MODIFY_MAC, ET, &sent5[20..])]);

    // Flood a single port (phy10)
    let sent6 = fwd_pkt.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 10, 5), msg.6)?;
    let sent7 = fwd_pkt.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 10, 5), msg.7)?;
    let sent8 = fwd_pkt.send_ipv4(phy0.mac, Ipv4Addr::new(10, 0, 10, 5), msg.8)?;
    expect_frames!(
        phy10,
        &[
            RxFrame::new(phy1.mac, ET, &sent6[20..]),
            RxFrame::new(phy1.mac, ET, &sent7[20..]),
            RxFrame::new(phy1.mac, ET, &sent8[20..]),
        ]
    );

    // Traffic counts
    assert_eq!(phy0.tx_count(), 1usize); // sent0
    assert_eq!(phy0.rx_count(), 1usize); // sent1

    assert_eq!(phy1.tx_count(), 8usize); // sent1, sent2, msg.3, sent4, sent5, sent6, sent7, sent8
    assert_eq!(phy1.rx_count(), 1usize); // sent0

    assert_eq!(phy10.tx_count(), 0usize);
    assert_eq!(phy10.rx_count(), 6usize); // sent2, sent4, sent5, sent6, sent7, sent8 (msg.3 dropped) via switch -> user_program -> switch

    Ok(())
}
