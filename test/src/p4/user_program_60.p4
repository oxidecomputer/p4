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

// Written for eth/ipv4 traffic, with or without UDP.
parser parse(
    packet_in pkt,
    out headers_t hdr,
    inout ingress_metadata_t ingress,
) {
    state start {
        pkt.extract(hdr.ethernet);
        if (hdr.ethernet.ether_type == 16w0x0800) {
            transition ipv4;
        } else {
            transition accept;
        }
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

// User program: may only modify or drop. It never chooses a port;
// it returns a drop indicator in egress.port (0 = continue, 1 = drop).
// drop:     switch.p4 drops it on 0x8001 without parsing it again
// continue: switch.p4 parses the (possibly modified) packet and routes it.
control ingress(
    inout headers_t hdr,
    inout ingress_metadata_t ingress,
    inout egress_metadata_t egress,
) {

    action drop() { 
        egress.port = 16w1;
    }

    action set_src_mac(bit<48> mac) {
        hdr.ethernet.src_addr = mac;
    }

    action set_dst_mac(bit<48> mac) {
        hdr.ethernet.dst_addr = mac;
    }

    action set_src_ip(bit<32> addr) {
        hdr.ipv4.src_addr = addr;
    }

    action set_dst_ip(bit<32> addr) {
        hdr.ipv4.dst_addr = addr;
    }

    action set_ttl(bit<8> ttl) {
        hdr.ipv4.ttl = ttl;
    }

    // UDP setters only affect UDP packets (hdr.udp is invalid otherwise).
    action set_src_port(bit<16> p) {
        hdr.udp.src_port = p;
    }

    action set_dst_port(bit<16> p) {
        hdr.udp.dst_port = p;
    }

    // Per-flow rules. UDP fields must be wildcarded in rules for non-UDP traffic.
    table tbl {
        key = {
            hdr.ethernet.src_addr: ternary;
            hdr.ethernet.dst_addr: ternary;
            hdr.ipv4.src_addr:     ternary;
            hdr.ipv4.dst_addr:     ternary;
            hdr.ipv4.protocol:     ternary;
            hdr.udp.src_port:      ternary;
            hdr.udp.dst_port:      ternary;
        }
        actions = { 
            drop;
            set_src_mac;
            set_dst_mac;
            set_src_ip;
            set_dst_ip;
            set_ttl;
            set_src_port;
            set_dst_port; 
        }
        default_action = NoAction;
    }

    apply {
        egress.port = 16w0;     // default: continue (p4rs needs a port set or it discards)
        tbl.apply();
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