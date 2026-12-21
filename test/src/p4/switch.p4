#include <core.p4>
#include <dynamic_softnpu.p4>

SoftNPU(
    parse(),
    ingress(),
    egress()
) main;

struct headers_t {
    ethernet_t ethernet;
    ipv4_t ipv4;
    udp_t udp;
}

header ethernet_t {
    bit<48> dst_addr;
    bit<48> src_addr;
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

header udp_t {
    bit<16> src_port;
    bit<16> dst_port;
    bit<16> len;
    bit<16> checksum;
}

parser parse(
    packet_in pkt,
    out headers_t hdr,
    inout ingress_metadata_t ingress,
){
    state start {
        pkt.extract(hdr.ethernet);
        transition ipv4;
    }

    state ipv4 {
        pkt.extract(hdr.ipv4);
        if (hdr.ipv4.protocol == 8w17) {
            transition udp;
        } else {
            transition accept;
        }
    }

    state udp {
        pkt.extract(hdr.udp);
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

    table program_jump {
        key = {
            hdr.ipv4.src_addr: ternary;
            hdr.ipv4.dst_addr: ternary;
            hdr.udp.src_port: ternary;
            hdr.udp.dst_port: ternary;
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

control ingress(
    inout headers_t hdr,
    inout ingress_metadata_t ingress,
    inout egress_metadata_t egress,
) {
    configure_programs() configure_programs;
    default_traffic_flow() default_traffic_flow;

    apply {
        // Return pass from a user program: the tag carries the port it chose.
        // ingress.port is stored LE in an Msb0 bitvec, so the 0x8000 flag is bit index 8, not 15.
        if (ingress.port[8:8] == 1w1) {
            // Drop: 0x8000 | 0x7fff. Must come first, since 0xffff also has the 0x4000 bit set.
            if (ingress.port == 16w0xffff) {
                egress.drop = true;
                return;
            }

            // Modify: 0x4000 bit set. LE storage puts bit 14 at index 9 (bit 15 is at 8).
            if (ingress.port[9:9] == 1w1) {
                hdr.ethernet.src_addr = 48w0x020000000010;
                egress.port = ingress.port - 16w0xc000;
                return;
            }

            // Forward
            egress.port = ingress.port - 16w0x8000;
            return;
        }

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