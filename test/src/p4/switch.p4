#include <core.p4>
#include <dynamic_softnpu.p4>

SoftNPU(
    parse(),
    ingress(),
    egress()
) main;

struct headers_t {
    ethernet_t ethernet;
    vlan_t     vlan;
    ipv4_t     ipv4;
    ipv6_t     ipv6;
    udp_t      udp;
    tcp_t      tcp;
}

header ethernet_t {
    bit<48> dst_addr;
    bit<48> src_addr;
    bit<16> ether_type;
}

header vlan_t {
    bit<16> tci;
    bit<16> ether_type;
}

header ipv4_t {
    bit<4>  version;
    bit<4>  ihl;
    bit<8>  diffserv;
    bit<16> total_len;
    bit<16> identification;
    bit<3>  flags;
    bit<13> frag_offset;
    bit<8>  ttl;
    bit<8>  protocol;
    bit<16> hdr_checksum;
    bit<32> src_addr;
    bit<32> dst_addr;
}

header ipv6_t {
    bit<4>   version;
    bit<8>   traffic_class;
    bit<20>  flow_label;
    bit<16>  payload_len;
    bit<8>   next_hdr;
    bit<8>   hop_limit;
    bit<128> src_addr;
    bit<128> dst_addr;
}

header udp_t {
    bit<16> src_port;
    bit<16> dst_port;
    bit<16> len;
    bit<16> checksum;
}

header tcp_t {
    bit<16> src_port;
    bit<16> dst_port;
    bit<32> seq_no;
    bit<32> ack_no;
    bit<4>  data_offset;
    bit<4>  res;
    bit<8>  flags;
    bit<16> window;
    bit<16> checksum;
    bit<16> urgent_ptr;
}

// Headers that aren't present stay invalid; unparsed bytes pass through as payload.
parser parse(
    packet_in pkt,
    out headers_t hdr,
    inout ingress_metadata_t ingress,
){
    // Return pass with the drop indicator (0x8001): skip parsing entirely.
    // ingress drops on ingress.port alone, no headers needed.
    state start {
        if (ingress.port == 16w0x8001) {
            transition accept;
        } else {
            transition ethernet;
        }
    }

    state ethernet {
        pkt.extract(hdr.ethernet);
        if (hdr.ethernet.ether_type == 16w0x8100) {
            transition vlan;
        } else {
            if (hdr.ethernet.ether_type == 16w0x0800) {
                transition ipv4;
            } else {
                if (hdr.ethernet.ether_type == 16w0x86dd) {
                    transition ipv6;
                } else {
                    transition accept;
                }
            }
        }
    }

    state vlan {
        pkt.extract(hdr.vlan);
        if (hdr.vlan.ether_type == 16w0x0800) {
            transition ipv4;
        } else {
            if (hdr.vlan.ether_type == 16w0x86dd) {
                transition ipv6;
            } else {
                transition accept;
            }
        }
    }

    state ipv4 {
        pkt.extract(hdr.ipv4);
        if (hdr.ipv4.protocol == 8w17) {
            transition udp;
        } else {
            if (hdr.ipv4.protocol == 8w6) {
                transition tcp;
            } else {
                transition accept;
            }
        }
    }

    state ipv6 {
        pkt.extract(hdr.ipv6);
        if (hdr.ipv6.next_hdr == 8w17) {
            transition udp;
        } else {
            if (hdr.ipv6.next_hdr == 8w6) {
                transition tcp;
            } else {
                transition accept;
            }
        }
    }

    state udp {
        pkt.extract(hdr.udp);
        transition accept;
    }

    state tcp {
        pkt.extract(hdr.tcp);
        transition accept;
    }
}

control configure_programs(
    inout headers_t hdr,
    inout ingress_metadata_t ingress,
    inout egress_metadata_t egress,
) {
    ResubmitExec() rex;

    action set_user_program_id(bit<16> program_id) {
        ingress.user_program = program_id;
    }

    // Dispatch: which user program (if any) sees this packet. 
    // Fields for headers a packet doesn't have must be wildcarded in the entry.
    table program_jump {
        key = {
            hdr.vlan.tci:          ternary;
            hdr.ethernet.src_addr: ternary;
            hdr.ethernet.dst_addr: ternary;
            hdr.ipv4.src_addr:     ternary;
            hdr.ipv4.dst_addr:     ternary;
            hdr.ipv6.src_addr:     ternary;
            hdr.ipv6.dst_addr:     ternary;
            hdr.udp.src_port:      ternary;
            hdr.udp.dst_port:      ternary;
            hdr.tcp.src_port:      ternary;
            hdr.tcp.dst_port:      ternary;
        }
        actions = {
            set_user_program_id;
        }
        default_action = NoAction;
    }

    apply {
        ingress.user_program = 16w0;
        program_jump.apply();

        if (ingress.user_program != 16w0) {
            rex.jump(egress, ingress.user_program);
        }
    }
}

// First pass, no user program: fixed port-to-port forwarding.
control default_traffic_flow(
    inout headers_t hdr,
    inout ingress_metadata_t ingress,
    inout egress_metadata_t egress,
) {
    action drop() { 
        egress.drop = true;
    }

    action forward(bit<16> port) {
        egress.port = port;
    }

    table program {
        key = {
            ingress.port: exact;
        }
        actions = {
            drop;
            forward;
        }
        default_action = drop;
        const entries = {
            16w0 : forward(16w1);
            16w1 : forward(16w0);
        }
    }

    apply {
        program.apply();
    }
}

// Return pass: the system program resumes on the post-user-program packet
// (unchanged or modified) and makes its own forwarding decision. A packet the
// user program modified into something unroutable misses and is dropped.
control post_user_program(
    inout headers_t hdr,
    inout ingress_metadata_t ingress,
    inout egress_metadata_t egress,
) {
    action forward(bit<16> port) {
        egress.port = port;
    }

    action drop() {
        egress.drop = true;
    }

    table route_ipv4 {
        key = {
            hdr.ipv4.dst_addr: lpm;
        }
        actions = {
            forward;
            drop;
        }
        default_action = drop;
    }

    table route_ipv6 {
        key = {
            hdr.ipv6.dst_addr: lpm;
        }
        actions = {
            forward;
            drop;
        }
        default_action = drop;        
    }

    apply {
        if (hdr.ipv4.isValid()) {
            route_ipv4.apply();
        } else {
            if (hdr.ipv6.isValid()) {
                route_ipv6.apply();
            } else {
                egress.drop = true;
            }
        }
    }
}

control ingress(
    inout headers_t hdr,
    inout ingress_metadata_t ingress,
    inout egress_metadata_t egress,
) {
    configure_programs() configure_programs;
    default_traffic_flow() default_traffic_flow;
    post_user_program() post_user_program;

    apply {
        // Return pass from a user program: ingress.port = 0x8000 | drop indicator
        // (0 = continue, 1 = drop). User programs never choose ports.
        // ingress.port is stored LE in an Msb0 bitvec, so the 0x8000 flag is bit index 8, not 15.
        if (ingress.port[8:8] == 1w1) {
            // Drop: the parser skipped this packet, so no headers are valid.
            if (ingress.port == 16w0x8001) {
                egress.drop = true;
                return;
            }
            // Continue: re-parsed (possibly modified) packet, route it.
            post_user_program.apply(hdr, ingress, egress);
            return;
        }

        // First pass
        configure_programs.apply(hdr, ingress, egress);
        if (ingress.user_program == 16w0) {
            default_traffic_flow.apply(hdr, ingress, egress);
        }
    }
}

control egress(
    inout headers_t hdr,
    inout ingress_metadata_t ingress,
    inout egress_metadata_t egress,
) {
    apply {

    }
}