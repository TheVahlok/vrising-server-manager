using BepInEx;
using BepInEx.Logging;
using BepInEx.Unity.IL2CPP;
using Il2CppInterop.Runtime.Attributes;
using ProjectM;
using ProjectM.Network;
using ProjectM.Scripting;
using ProjectM.Tiles;
using Stunlock.Core;
using System.Text.Json;
using Unity.Collections;
using Unity.Entities;
using Unity.Mathematics;
using Unity.Transforms;
using UnityEngine;

namespace VRisingManager.Items;

[BepInPlugin(Id, "VRising Manager Items", "1.0.2")]
public sealed class Plugin : BasePlugin
{
    private const string Id = "TheVahlok.VRisingManager.Items";
    private ItemPump? pump;

    public override void Load()
    {
        var args = Environment.GetCommandLineArgs();
        int option = Array.IndexOf(args, "-vrmanagerItems");
        if (option < 0 || option + 1 == args.Length || !Directory.Exists(args[option + 1]))
            return;

        pump = AddComponent<ItemPump>();
        pump.Initialize(args[option + 1], Log);
    }

    public override bool Unload()
    {
        if (pump != null)
            UnityEngine.Object.Destroy(pump);
        return true;
    }
}

public sealed class ItemPump : MonoBehaviour
{
    public ItemPump(IntPtr pointer) : base(pointer) {}

    private string? directory;
    private ManualLogSource? logger;
    private World? world;
    private long nextPoll;
    private long nextHeartbeat;

    [HideFromIl2Cpp]
    internal void Initialize(string path, ManualLogSource log)
    {
        directory = path;
        logger = log;
    }

    // Unity invokes Update on the main thread even when no inventory system has work.
    private void Update()
    {
        long now = Environment.TickCount64;
        if (directory is null || now < nextPoll)
            return;

        nextPoll = now + 250;
        try
        {
            if (world == null || !world.IsCreated)
                world = World.s_AllWorlds.ToArray().FirstOrDefault(candidate => candidate.Name == "Server");
            var mapper = world?.GetExistingSystemManaged<ServerScriptMapper>();
            if (world == null || mapper == null)
                return;
            var game = mapper.GetServerGameManager();
            if (!game.ItemLookupMap.IsCreated)
                return;

            if (now >= nextHeartbeat)
            {
                Write(Path.Combine(directory, "ready-v3"), Environment.ProcessId.ToString());
                nextHeartbeat = now + 1000;
            }

            foreach (string request in Directory.EnumerateFiles(directory, "*.request").Take(4))
                Handle(world.EntityManager, game, request);
        }
        catch (Exception error)
        {
            nextPoll = now + 2000;
            logger?.LogWarning(error);
        }
    }

    private void Handle(EntityManager entities, ServerGameManager game, string path)
    {
        string claimed = Path.ChangeExtension(path, ".claimed");
        try
        {
            File.Move(path, claimed);
        }
        catch (FileNotFoundException)
        {
            return; // The manager canceled before we claimed it.
        }

        string result;
        try
        {
            var request = JsonSerializer.Deserialize<Request>(File.ReadAllText(claimed));
            result = JsonSerializer.Serialize(Process(entities, game, request));
        }
        catch (Exception error)
        {
            logger?.LogWarning(error);
            result = JsonSerializer.Serialize(new Reply("unknown", 0));
        }

        try
        {
            Write(Path.ChangeExtension(path, ".reply"), result);
        }
        finally
        {
            File.Delete(claimed);
        }
    }

    private static Reply Process(EntityManager entities, ServerGameManager game, Request? request)
    {
        if (request?.SteamId is not { Length: 17 } ||
            request.Expires < DateTimeOffset.UtcNow.ToUnixTimeSeconds() ||
            !ulong.TryParse(request.SteamId, out ulong steamId))
            return new Reply("invalid", 0);

        if (request.Action == "teleport")
            return Teleport(entities, game, steamId, request);
        if (request.Action is not null || request.Amount is < 1 or > 1000)
            return new Reply("invalid", 0);
        return Deliver(entities, game, steamId, request);
    }

    private static Reply Deliver(EntityManager entities, ServerGameManager game, ulong steamId, Request gift)
    {
        var item = new PrefabGUID(gift.Item);
        if (!game.ItemLookupMap.ContainsKey(item))
            return new Reply("item", 0);

        var character = FindCharacter(entities, steamId);
        if (character == Entity.Null)
            return new Reply("offline", 0);

        var response = game.TryAddInventoryItem(character, item, gift.Amount);
        int added = response.Result switch
        {
            AddItemResult.Success_Complete or AddItemResult.Success_Equipped => gift.Amount,
            AddItemResult.Success_Partial => Math.Clamp(gift.Amount - response.RemainingAmount, 0, gift.Amount),
            _ => 0,
        };
        return new Reply(added > 0 ? "ok" : "inventory", added);
    }

    private static Reply Teleport(EntityManager entities, ServerGameManager game, ulong steamId, Request request)
    {
        var source = FindCharacter(entities, steamId);
        if (source == Entity.Null)
            return new Reply("offline", 0);

        float3 position;
        if (request.TargetSteamId is not null)
        {
            if (request.TargetSteamId.Length != 17 || !ulong.TryParse(request.TargetSteamId, out ulong targetId) || steamId == targetId)
                return new Reply("invalid", 0);
            var target = FindCharacter(entities, targetId);
            if (target == Entity.Null || !entities.HasComponent<Translation>(target))
                return new Reply("destination-offline", 0);
            position = entities.GetComponentData<Translation>(target).Value;
        }
        else
        {
            if (request.X is not float x || request.Z is not float z || !float.IsFinite(x) || !float.IsFinite(z) ||
                x is < -2700 or > -250 || z is < -2050 or > 350)
                return new Reply("invalid", 0);
            if (!TryFindGround(game, x, z, out position))
                return new Reply("ground", 0);
        }

        TeleportUtilityServer.Teleport(entities, source, position);
        return new Reply("moved", 0);
    }

    private static Entity FindCharacter(EntityManager entities, ulong steamId)
    {
        var query = entities.CreateEntityQuery(ComponentType.ReadOnly<User>());
        try
        {
            var users = query.ToEntityArray(Allocator.Temp);
            try
            {
                foreach (var entity in users)
                {
                    var user = entities.GetComponentData<User>(entity);
                    var character = user.LocalCharacter._Entity;
                    if (user.PlatformId == steamId && user.IsConnected && entities.Exists(character))
                        return character;
                }
                return Entity.Null;
            }
            finally
            {
                users.Dispose();
            }
        }
        finally
        {
            query.Dispose();
        }
    }

    internal static bool TryFindGround(ServerGameManager game, float x, float z, out float3 position)
    {
        position = default;
        if (!game.TryGetSingleton<TileWorldSingleton>(out var singleton))
            return false;

        var world = singleton.GetTileWorld();
        var xz = new float2(x, z);
        var tile = TileCoordinate.FromWorldPos(xz, 0).xz;
        for (byte level = 0; level < 16; level++)
        {
            if (!world.TryGetGameplayHeight(ref xz, level, out float height, true) ||
                !float.IsFinite(height) || !world.GetIsGrounded(tile, level) ||
                !world.TryGetCellTileLayer(tile, level, out var cell, out var layer, out var localTile) ||
                layer.GetTile_SingleFlag(cell, localTile, MapCollisionFlags.CollideNormalMovement))
                continue;
            position = new float3(x, height, z);
            return true;
        }
        return false;
    }

    private static void Write(string path, string value)
    {
        string staging = path + ".tmp";
        File.WriteAllText(staging, value);
        File.Move(staging, path, true);
    }

    private sealed record Request(
        string? SteamId, int Item, int Amount, long Expires,
        string? Action, string? TargetSteamId, float? X, float? Z);
    private sealed record Reply(string Status, int Added);
}
