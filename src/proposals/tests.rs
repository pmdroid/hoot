use super::*;
use crate::sandbox::{
    seed::{DiskId, JobKind, Target, tree},
    verify::{Base, Content, Op, Scope, Verified},
};

fn example() -> Result<(Job, Frozen, Sealed, Tree)> {
    let job = crate::fixtures::job("100.000001");
    let mut tree = Tree::default();
    tree.nodes.insert(
        "src/main.rs".into(),
        Node::File {
            executable: false,
            content: b"before\nold\nafter\n".to_vec(),
        },
    );
    let manifest = tree.manifest();
    let binding = Binding {
        job: job.id,
        kind: JobKind::Interactive,
        disk: DiskId(Uuid::new_v4()),
        target: Target {
            repository: "owner/repo".into(),
            provider: "github_code".into(),
            connection: "github".into(),
            connection_revision: 1,
            connection_digest: "credential".into(),
            policy_revision: 2,
        },
        commit: "1".repeat(40),
        archive_sha256: "a".repeat(64),
        manifest_digest: manifest.digest(),
        manifest,
    };
    let patch = Patch {
        format: verify::FORMAT,
        base: Base {
            commit: binding.commit.clone(),
            manifest_digest: binding.manifest_digest.clone(),
        },
        ops: vec![Op::Modify {
            path: "src/main.rs".into(),
            old_mode: tree::MODE_FILE,
            old_sha256: tree::sha256(b"before\nold\nafter\n"),
            new: Content::Text {
                executable: false,
                text: "before\nnew\nafter\n".into(),
            },
        }],
    };
    let verified = Verified {
        patch_digest: patch.digest()?,
        manifest_digest: verify::apply(&patch, &tree, &binding)?.manifest().digest(),
        changed: vec!["src/main.rs".into()],
        patch,
    };
    let result = Sealed::new(
        verified,
        &binding,
        &job.actor,
        Scope {
            team: job.team_id.clone(),
            channel: job.channel.clone(),
            root: job.root.clone(),
        },
        &[],
        Utc::now(),
        TimeDelta::minutes(10),
    )?;
    let mut frozen = Frozen {
        id: job.id,
        result: result.id,
        provider: binding.target.provider.clone(),
        repository: binding.target.repository.clone(),
        repository_id: 123,
        base: binding.commit,
        target: "main".into(),
        branch: publish::branch(job.id),
        title: "Replace old line".into(),
        digest: result.patch_digest.clone(),
        grant: "grant".into(),
        source: result.job,
        policy_revision: 2,
        connection_revision: 1,
        scope_revision: job.scope_revision,
        actor: job.actor.clone(),
        channel: job.channel.clone(),
        root: job.root.clone(),
        expires: result.expires,
        review: String::new(),
    };
    frozen.review = render(&frozen, &result.patch, &tree, &result.binding)?;
    Ok((job, frozen, result, tree))
}

#[test]
fn a_review_shows_the_verified_diff_and_refuses_changed_inputs() -> Result<()> {
    let (job, mut frozen, mut result, _) = example()?;
    let grant = Some("grant");
    frozen.matches(&job, job.id, &result, grant)?;
    for value in [
        "owner/repo",
        "src/main.rs",
        "main",
        "Replace old line",
        "+1 −1",
        "-old\n+new\n",
        "CI",
        &frozen.branch,
        &result.base,
        &result.patch_digest,
    ] {
        assert!(frozen.review.contains(value), "{value}");
    }
    assert!(frozen.matches(&job, job.id, &result, None).is_err());
    assert!(frozen.matches(&job, job.id, &result, Some("new")).is_err());
    let mut other = job.clone();
    other.actor.push('X');
    assert!(frozen.matches(&other, job.id, &result, grant).is_err());
    frozen.branch.push('x');
    assert!(frozen.matches(&job, job.id, &result, grant).is_err());
    frozen.branch.pop();
    result.binding.target.policy_revision += 1;
    assert!(frozen.matches(&job, job.id, &result, grant).is_err());
    result.binding.target.policy_revision -= 1;
    frozen.expires = Utc::now();
    assert!(frozen.matches(&job, job.id, &result, grant).is_err());
    frozen.expires = result.expires;
    result.patch.ops.clear();
    assert!(frozen.matches(&job, job.id, &result, grant).is_err());
    Ok(())
}

#[test]
fn a_hunk_cannot_hide_unreviewed_content() -> Result<()> {
    let mut diff = String::new();
    hunk(&mut diff, "first\n", "first\nlast")?;
    assert!(diff.contains("+last\n\\ No newline"));
    assert!(hunk(&mut diff, "", &"x".repeat(MAX_CARD + 1)).is_err());
    assert!(hunk(&mut diff, "", "bad\u{202e}path").is_err());
    Ok(())
}

async fn turn(app: &App, actor: &str, ts: &str) -> Result<Job> {
    let event = crate::Event {
        event_id: format!("E{ts}"),
        team_id: app.config.team_id.clone(),
        channel: "C1".into(),
        root: "1.0".into(),
        actor: actor.into(),
        ts: ts.into(),
        text: "Review this result".into(),
        mention: true,
    };
    assert!(crate::queue::admit(app, &event).await?);
    Ok(crate::queue::claim(app).await?.unwrap())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn only_the_requester_can_cancel_and_both_expiry_and_cancel_destroy_the_patch(
    db: sqlx::PgPool,
) -> Result<()> {
    use crate::queue;
    let app = crate::fixtures::app(db).await;
    sqlx::query("UPDATE workspace SET active=true,reply_mode='threads',channel='C1',
           linear_scope='workspace',linear_key_revision=1,model='google/flash',tools=true WHERE team_id='T1'")
        .execute(&app.db).await?;
    crate::settings::fixture_connection(&app, "linear").await?;
    crate::fixtures::activate_channel(&app).await;
    let job = turn(&app, "U1", "1.0").await?;
    let id = job.id;
    let action = Action::ProposePr(ProposePr {
        result: Uuid::new_v4(),
        title: "A change".into(),
    });
    sqlx::query("UPDATE queue_runs SET proposal=$2,proposal_until=clock_timestamp()+interval '10 minutes' WHERE id=$1")
        .bind(id).bind(json!({"action":action,"ephemeral":true,"target":{"review":id}})).execute(&app.db).await?;
    queue::complete(&app, &job, "Private review").await?;
    let send = queue::claim(&app).await?.unwrap();
    assert!(queue::mark_sending(&app, &send).await?);
    queue::confirm(&app, &send, "1.1").await?;
    let pending = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT (SELECT count(*) FROM sandbox_results)+(SELECT count(*) FROM pr_reviews)",
        )
        .fetch_one(&app.db)
    };
    for expired in [true, false] {
        // Neither expiry nor cancellation needs the ability to decrypt a patch.
        sqlx::query("WITH result AS (
            INSERT INTO sandbox_results(id,team_id,generation,channel,root,actor,scope_revision,sandbox_revision,run_id,key_id,sealed,expires_at)
            SELECT gen_random_uuid(),team_id,generation,channel,root,actor,scope_revision,1,id,'key','sealed',expires_at
            FROM queue_runs WHERE id=$1 RETURNING *
        ) INSERT INTO pr_reviews(run_id,result_id,team_id,generation,key_id,sealed,expires_at)
          SELECT run_id,id,team_id,generation,key_id,sealed,CASE WHEN $2 THEN now()-interval '1 second' ELSE now()+interval '1 minute' END FROM result")
          .bind(id).bind(expired).execute(&app.db).await?;
        cleanup(&app).await?;
        if expired {
            assert_eq!(pending().await?, 0);
            continue;
        }
        let other = turn(&app, "U2", "2.0").await?;
        assert!(queue::consume_proposal(&app, &other, id).await?.is_none());
        queue::cancel(&app, &other).await?;
        assert_eq!(pending().await?, 2);
        let owner = turn(&app, "U1", "3.0").await?;
        let outcome = crate::actions::decide(
            &app,
            &owner,
            id,
            true,
            tokio::time::Instant::now() + std::time::Duration::from_secs(10),
        )
        .await?;
        assert!(matches!(outcome, worker::Read::Edit(Outcome::Cancelled)));
        assert_eq!(pending().await?, 0);
        assert!(queue::consume_proposal(&app, &owner, id).await?.is_none());
    }
    Ok(())
}
