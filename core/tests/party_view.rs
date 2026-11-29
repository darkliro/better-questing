//! The party screen's data path: the manager, the party snapshot and the client projection.
//!
//! Every step is the one the native adapter performs: a `PartyAction` reaches
//! [`PartyManager`], the server answers with a `PartyState`, and the screen's cache projects it.

use better_questing_core::client::ClientQuestState;
use better_questing_core::net::{
    PartyAction, QuestSnapshotBook, ServerQuestPacket, decode_server_packet, encode_server_packet,
};
use better_questing_core::ui::{PartyView, Rect, UiEffect, UiIntent};
use better_questing_core::{
    Chapter, ChapterId, PartyError, PartyId, PartyManager, PlayerId, Progress, Quest, QuestBook,
    QuestId, RewardPolicy, Task,
};

fn player(name: &str) -> PlayerId {
    PlayerId::new(name).expect("a legal player id")
}

fn book() -> QuestBook {
    let quest = Quest::new(QuestId::new("a").expect("quest"), "Alpha").task(Task::Checkbox {
        label: "Confirm".to_owned(),
    });
    let chapter = Chapter::new(ChapterId::new("one").expect("chapter"), "One").quest(quest);
    QuestBook::new([chapter]).expect("valid book")
}

/// What the server sends for `player`: its party, and the invitations it received.
fn snapshot_for(
    manager: &PartyManager,
    player: &PlayerId,
    online: &[PlayerId],
    now: u64,
) -> ServerQuestPacket {
    let party = manager.party_of(player).and_then(|party| {
        let mut info = manager.info(party.id)?;
        for member in &mut info.members {
            member.online = online.contains(&member.player);
        }
        Some(info)
    });
    ServerQuestPacket::PartyState {
        party,
        invites: manager.invites_of(player, now),
    }
}

fn client_for(viewer: &PlayerId) -> ClientQuestState {
    let book = book();
    let mut progress = Progress::new();
    progress.ensure(&book);
    let mut client = ClientQuestState::default();
    client.set_viewport(Rect::new(0, 0, 400, 300));
    client.receive(ServerQuestPacket::Snapshot {
        snapshot: QuestSnapshotBook::build("gtnh", &book, &progress),
        statuses: Vec::<(QuestId, better_questing_core::QuestStatus)>::new()
            .into_iter()
            .collect(),
        book: Some(book),
        progress: Some(progress),
    });
    client.set_viewer(viewer.clone());
    client
}

#[test]
fn create_invite_accept_leave_reaches_every_panel() {
    let mut manager = PartyManager::new();
    let ana = player("ana");
    let bob = player("bob");
    let online = [ana.clone(), bob.clone()];
    let now = 100;

    // Ana has no party and no invitation: the panel offers creation only.
    let mut ana_client = client_for(&ana);
    ana_client.receive(snapshot_for(&manager, &ana, &online, now));
    assert!(ana_client.party_view.is_none());
    assert!(ana_client.party_invites.is_empty());

    // Create, then name the party through the rename action the screen sends with it.
    let party = manager
        .create(&ana, RewardPolicy::PerPlayer)
        .expect("created");
    manager.rename(&ana, "The Guild").expect("renamed");
    ana_client.receive(snapshot_for(&manager, &ana, &online, now));
    let view = ana_client.party_view.as_ref().expect("party view");
    assert_eq!(view.name.as_deref(), Some("The Guild"));
    assert!(view.is_leader);
    assert_eq!(view.members.len(), 1);
    assert!(view.members[0].leader && view.members[0].online);

    // Invite Bob: the invitation reaches Bob while he is still in no party.
    assert_eq!(manager.invite(&ana, &bob).expect("invited"), party);
    let mut bob_client = client_for(&bob);
    bob_client.receive(snapshot_for(&manager, &bob, &online, now));
    assert!(bob_client.party_view.is_none());
    assert_eq!(bob_client.party_invites.len(), 1);
    let invite = &bob_client.party_invites[0];
    assert_eq!(invite.party, party);
    assert_eq!(invite.name.as_deref(), Some("The Guild"));
    assert_eq!(invite.leader, ana);

    // Accepting moves Bob into the party; both panels see two members.
    manager.join_at(&bob, party, now).expect("joined");
    bob_client.receive(snapshot_for(&manager, &bob, &online, now));
    ana_client.receive(snapshot_for(&manager, &ana, &online, now));
    let bob_view: &PartyView = bob_client.party_view.as_ref().expect("party view");
    assert!(!bob_view.is_leader);
    assert_eq!(bob_view.members.len(), 2);
    assert!(bob_view.members.iter().any(|member| member.player == ana));
    assert!(bob_view.members.iter().all(|member| !member.can_kick));
    assert!(bob_client.party_invites.is_empty());
    assert_eq!(
        ana_client.party_view.as_ref().expect("view").members.len(),
        2
    );
    assert!(
        ana_client
            .party_view
            .as_ref()
            .expect("view")
            .members
            .iter()
            .any(|member| member.can_kick && member.player == bob)
    );

    // Bob leaving empties his panel and drops him from Ana's.
    manager.leave(&bob).expect("left");
    bob_client.receive(snapshot_for(&manager, &bob, &online, now));
    ana_client.receive(snapshot_for(&manager, &ana, &online, now));
    assert!(bob_client.party_view.is_none());
    assert_eq!(
        ana_client.party_view.as_ref().expect("view").members.len(),
        1
    );
}

#[test]
fn kick_and_decline_follow_the_manager_rules() {
    let mut manager = PartyManager::new();
    let ana = player("ana");
    let bob = player("bob");
    let cid = player("cid");
    let now = 50;

    let party = manager
        .create(&ana, RewardPolicy::SharedOnce)
        .expect("created");
    let _ = manager.invite_at(&ana, &bob, now, Some(60));
    let _ = manager.invite_at(&ana, &cid, now, Some(1));
    manager.join_at(&bob, party, now).expect("joined");

    // An expired invitation is no longer listed, even before the sweep.
    assert!(manager.invites_of(&cid, 52).is_empty());
    assert_eq!(manager.expire_invites(52), 1);
    assert_eq!(manager.invites_of(&bob, now).len(), 0);

    // Only the leader kicks, and never themselves.
    assert!(matches!(
        manager.kick(&bob, &ana),
        Err(PartyError::NotLeader { .. })
    ));
    assert!(matches!(
        manager.kick(&ana, &ana),
        Err(PartyError::CannotKickSelf)
    ));
    manager.kick(&ana, &bob).expect("kicked");

    // A declining invitee is removed from the invite list without joining.
    let _ = manager.invite(&ana, &cid);
    assert_eq!(manager.invites_of(&cid, now).len(), 1);
    manager.decline(&cid, party).expect("declined");
    assert!(manager.invites_of(&cid, now).is_empty());
    assert!(manager.party_of(&cid).is_none());
}

#[test]
fn the_party_snapshot_survives_the_wire() {
    let mut manager = PartyManager::new();
    let ana = player("ana");
    let bob = player("bob");
    let party = manager
        .create(&ana, RewardPolicy::PerPlayer)
        .expect("created");
    let _ = manager.invite(&ana, &bob);

    let packet = snapshot_for(&manager, &bob, &[ana.clone(), bob.clone()], 0);
    let bytes = encode_server_packet(&packet).expect("encoded");
    let decoded = decode_server_packet(&bytes).expect("decoded");
    assert_eq!(decoded, packet);
    match decoded {
        ServerQuestPacket::PartyState {
            party: none,
            invites,
        } => {
            assert!(none.is_none());
            assert_eq!(invites.len(), 1);
            assert_eq!(invites[0].party, party);
            assert_eq!(invites[0].leader, ana);
        }
        other => panic!("unexpected packet: {other:?}"),
    }
}

#[test]
fn the_screen_intent_forwards_every_party_action() {
    let mut client = client_for(&player("ana"));
    let actions = [
        PartyAction::Create {
            policy: RewardPolicy::SharedOnce,
        },
        PartyAction::Invite {
            player: player("bob"),
        },
        PartyAction::Join {
            party: PartyId::new(3).expect("party").get(),
        },
        PartyAction::Accept,
        PartyAction::Decline { party: 3 },
        PartyAction::Leave,
        PartyAction::Kick {
            player: player("bob"),
        },
        PartyAction::Rename {
            name: "Guild".to_owned(),
        },
    ];
    for action in actions {
        assert_eq!(
            client.apply(UiIntent::PartyAction(action.clone())),
            vec![UiEffect::Party(action.clone())],
            "{action:?} is forwarded as-is"
        );
    }
}
