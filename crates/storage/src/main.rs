use rebuild_storage::{Delta, Store};
use std::env;
use std::error::Error;
use std::path::Path;

const USAGE: &str = "ofsf-assets COMMAND [ARGUMENTS]
  init
  create UID
  epoch UID
  transfer UID EXPECTED_EPOCH
  adjust UID EPOCH OPERATION_ID ITEM:SIGNED_DELTA ...
  publish CAMPAIGN ITEM:POSITIVE_AMOUNT ...
  claim UID EPOCH CAMPAIGN
  show UID
Set DATABASE_URL to the asset authority connection string. Use a dedicated new realm.";

fn parse_items(args: &[String]) -> Result<Vec<Delta>, Box<dyn Error>> {
    args.iter()
        .map(|s| {
            let (id, amount) = s.split_once(':').ok_or("expected ITEM:QUANTITY")?;
            Ok(Delta {
                item_id: id.parse()?,
                amount: amount.parse()?,
            })
        })
        .collect()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(command) = args.first() else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    if matches!(command.as_str(), "help" | "-h" | "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let store = Store::connect(&env::var("DATABASE_URL")?, 2).await?;
    match (command.as_str(), &args[1..]) {
        ("snapshot-import" | "snapshot-verify", [folder, identity, game, projection]) => {
            if command == "snapshot-import" {
                store.migrate().await?;
            }
            println!(
                "{}",
                store
                    .snapshot(
                        Path::new(folder),
                        identity,
                        game,
                        projection,
                        command == "snapshot-verify"
                    )
                    .await?
            );
        }
        ("init", []) => store.migrate().await?,
        ("create", [uid]) => store.create_player(uid.parse()?).await?,
        ("epoch", [uid]) => println!("{}", store.epoch(uid.parse()?).await?),
        ("transfer", [uid, epoch]) => {
            println!("{}", store.claim_epoch(uid.parse()?, epoch.parse()?).await?)
        }
        ("show", [uid]) => println!(
            "{}",
            serde_json::to_string(&store.balances(uid.parse()?).await?)?
        ),
        ("publish", [campaign, items @ ..]) => {
            store
                .publish_campaign(campaign, &parse_items(items)?)
                .await?
        }
        ("claim", [uid, epoch, campaign]) => {
            let receipt = store
                .claim_campaign(uid.parse()?, epoch.parse()?, campaign)
                .await?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        ("adjust", [uid, epoch, key, items @ ..]) => {
            let receipt = store
                .apply(uid.parse()?, epoch.parse()?, key, &parse_items(items)?)
                .await?;
            println!("{}", serde_json::to_string(&receipt)?);
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
