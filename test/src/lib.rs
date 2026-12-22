#![allow(clippy::too_many_arguments)]

#[cfg(test)]
mod arithmetic;
#[cfg(test)]
mod basic_router;
#[cfg(test)]
mod controller_multiple_instantiation;
#[cfg(test)]
mod decap;
#[cfg(test)]
mod disag_router;
#[cfg(test)]
mod dload;
#[cfg(test)]
mod dynamic_router;
#[cfg(test)]
mod headers;
#[cfg(test)]
mod hub;
#[cfg(test)]
mod ipv6;
#[cfg(test)]
mod mac_rewrite;
#[cfg(test)]
mod range;
#[cfg(test)]
mod user_program_10;
// TODO: convert to modify/drop model + build_jump_key
// #[cfg(test)]
// mod user_program_20;
// #[cfg(test)]
// mod user_program_30;
// #[cfg(test)]
// mod user_program_40;
// #[cfg(test)]
// mod user_program_50;
#[cfg(test)]
mod user_program_60;
#[cfg(test)]
mod table_in_egress_and_ingress;
#[cfg(test)]
mod vlan;
#[cfg(test)]
mod vlan_trunk;
#[cfg(test)]
mod vrf_router;

pub mod data;
pub mod dynamic_softnpu;
pub mod packet;
pub mod softnpu;
pub mod switch_program {
    p4_macro::use_p4!(p4 = "test/src/p4/switch.p4", pipeline_name = "main_pipeline");
}
