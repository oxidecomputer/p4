struct ingress_metadata_t {
    bit<16> port;
    bool nat; // XXX this should be a program specific thing
    bit<16> nat_id; // XXX this should be a program specific thing
    bool drop;
    bit<16> user_program;
    bool ip_match;
    bool port_match;
    bool ip_port_match;
}

struct egress_metadata_t {
    bit<16> port;
    bit<128> nexthop_v6;
    bit<32> nexthop_v4;
    bool drop;
    bool broadcast;
}

extern Checksum {
    bit<16> run<T>(in T data);
}

extern ResubmitExec {
    void jump(inout egress_metadata_t egress, bit<16> program_id);
}

