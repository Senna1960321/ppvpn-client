//! Replies to connections accepted from another interface should follow the
//! host's normal routing. A source-address exception would also take new
//! outbound connections from that address out of the tunnel.
use std::io;

use sail::platform::nft::{
    self, ct, ct_cmp, host_u32, ifname, meta_cmp, Batch, Chain, ChainType, CmpOp, CtKey, Expr,
    Hook, MetaKey, Reg, Table,
};

use super::{netlink::Netlink, Action, Family, Rule, Scope, TABLE_MAIN};

// "PPRP". Match all 32 bits and leave marks already owned by another program
// alone. Only locally emitted replies may use the corresponding policy rule.
const MARK: u32 = 0x5050_5250;
fn table(interface: &str) -> Table {
    Table::new(nft::Family::Inet, format!("ppvpn_replies_{interface}"))
}

pub(super) fn rule(scope: &Scope, family: Family) -> Rule {
    Rule {
        fwmark: Some((MARK, u32::MAX)),
        iif: Some("lo".into()),
        ..Rule::new(family, scope.rule_start - 1, Action::Table(TABLE_MAIN))
    }
}

/// Install only for enabled families (strict_route makes the others
/// unreachable). The nft transaction is last: on failure, undo only policy
/// rules added by this attempt and let the DNS/route guard start normally.
pub(super) fn start(
    scope: &Scope,
    netlink: &mut Netlink,
    current: &[Rule],
    owned: &[Rule],
) -> io::Result<Vec<Rule>> {
    let rules: Vec<_> = [Family::V4, Family::V6]
        .into_iter()
        .filter(|family| {
            owned
                .iter()
                .any(|r| r.family == *family && r.action == Action::Table(scope.table))
        })
        .map(|family| rule(scope, family))
        .collect();
    if rules.is_empty() {
        return Ok(rules);
    }
    let mut added = Vec::new();
    let result = (|| {
        for rule in &rules {
            if !current.contains(rule) {
                netlink.add_rule(rule)?;
                added.push(rule);
            }
        }
        install(&scope.interface)
    })();
    if let Err(e) = result {
        for rule in added {
            if let Err(undo) = netlink.delete_rule(rule) {
                tracing::warn!(%rule, error = %undo, "rolling back inbound reply rule");
            }
        }
        return Err(e);
    }
    Ok(rules)
}

fn install(interface: &str) -> io::Result<()> {
    let table = table(interface);
    let mut batch = Batch::new();
    batch.del_table_if_exists(&table);
    batch.add_table(&table);
    // INPUT sees locally delivered traffic, after the kernel has decided
    // not to forward it. A packet from the TUN or loopback is never tagged.
    batch.add_chain(
        &table,
        &Chain::base("inbound", ChainType::Filter, Hook::Input, -150),
    );
    let mut inbound = meta_cmp(MetaKey::IifName, CmpOp::Neq, ifname("lo").unwrap()).to_vec();
    let tun = ifname(interface).ok_or_else(|| io::Error::other("invalid TUN interface name"))?;
    inbound.extend(meta_cmp(MetaKey::IifName, CmpOp::Neq, tun.clone()));
    inbound.extend(ct_cmp(CtKey::Direction, CmpOp::Eq, [0]));
    inbound.extend(meta_cmp(MetaKey::Mark, CmpOp::Eq, host_u32(0)));
    inbound.extend(ct_cmp(CtKey::Mark, CmpOp::Eq, host_u32(0)));
    inbound.push(Expr::Immediate {
        dreg: Reg::R1,
        data: host_u32(MARK),
    });
    inbound.push(Expr::CtSet {
        key: CtKey::Mark,
        sreg: Reg::R1,
    });
    batch.add_rule(&table, "inbound", &inbound);

    // A route chain asks the kernel to repeat its initial route lookup
    // after the mark changes, including for the very first TCP SYN-ACK.
    batch.add_chain(
        &table,
        &Chain::base("reply", ChainType::Route, Hook::Output, -150),
    );
    let mut reply = meta_cmp(MetaKey::OifName, CmpOp::Eq, tun).to_vec();
    reply.extend(ct_cmp(CtKey::Direction, CmpOp::Eq, [1]));
    reply.extend(ct_cmp(CtKey::Mark, CmpOp::Eq, host_u32(MARK)));
    reply.extend(meta_cmp(MetaKey::Mark, CmpOp::Eq, host_u32(0)));
    reply.push(ct(CtKey::Mark));
    reply.push(Expr::MetaSet {
        key: MetaKey::Mark,
        sreg: Reg::R1,
    });
    batch.add_rule(&table, "reply", &reply);
    batch.commit().map_err(io::Error::other)
}

pub(super) fn ensure(interface: &str) -> io::Result<()> {
    let expected = table(interface);
    nft::list_tables(Some(nft::Family::Inet))
        .map_err(io::Error::other)
        .and_then(|tables| {
            if tables.iter().any(|t| t.name == expected.name) {
                Ok(())
            } else {
                install(interface)
            }
        })
}

pub(super) fn remove(interface: &str, had_reply_rules: bool) -> io::Result<()> {
    let mut batch = Batch::new();
    batch.del_table(&table(interface));
    match batch.commit() {
        // Cleanup is also called before the first start, including on
        // kernels without nf_tables.
        Err(e)
            if matches!(
                e.errno(),
                Some(libc::ENOENT | libc::EAFNOSUPPORT | libc::EPROTONOSUPPORT | libc::EOPNOTSUPP)
            ) =>
        {
            Ok(())
        }
        Err(e) if !had_reply_rules && matches!(e.errno(), Some(libc::EPERM | libc::EACCES)) => {
            Ok(())
        }
        result => result.map_err(io::Error::other),
    }
}
